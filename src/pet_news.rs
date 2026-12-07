use crate::config;
use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Color32, ViewportBuilder, ViewportCommand, ViewportId};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
const MAX_URL: usize = 2048;
const MAX_SOURCES: usize = 12;
const MAX_ARTICLES: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Category {
    Tech,
    Society,
    Custom,
}

impl Category {
    fn label(self) -> &'static str {
        match self {
            Self::Tech => "技术资讯",
            Self::Society => "社会热点",
            Self::Custom => "自定义",
        }
    }
}

const PRESETS: &[(&str, &str, Category)] = &[
    ("IT之家", "https://www.ithome.com/rss/", Category::Tech),
    ("少数派", "https://sspai.com/feed", Category::Tech),
    (
        "V2EX · 技术",
        "https://www.v2ex.com/feed/tab/tech.xml",
        Category::Tech,
    ),
    (
        "Rust 官方博客",
        "https://blog.rust-lang.org/feed.xml",
        Category::Tech,
    ),
    (
        "中新网 · 社会",
        "https://www.chinanews.com.cn/rss/society.xml",
        Category::Society,
    ),
    (
        "BBC 中文",
        "https://feeds.bbci.co.uk/zhongwen/simp/rss.xml",
        Category::Society,
    ),
];

#[derive(Clone, Serialize, Deserialize)]
struct Article {
    title: String,
    url: String,
    read: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Source {
    name: String,
    url: String,
    category: Category,
    enabled: bool,
    #[serde(default)]
    articles: Vec<Article>,
}

impl Source {
    fn merge(&mut self, mut articles: Vec<Article>) {
        let read: HashSet<_> = self
            .articles
            .iter()
            .filter(|article| article.read)
            .map(|article| &article.url)
            .collect();
        for article in &mut articles {
            article.read = read.contains(&article.url);
        }
        self.articles = articles;
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct State {
    enabled: bool,
    sources: Vec<Source>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            enabled: false,
            sources: PRESETS
                .iter()
                .map(|(name, url, category)| Source {
                    name: (*name).into(),
                    url: (*url).into(),
                    category: *category,
                    enabled: true,
                    articles: Vec::new(),
                })
                .collect(),
        }
    }
}

fn allowed_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= MAX_URL
}

fn subscription(value: &str) -> Result<Url> {
    let mut url = Url::parse(value.trim()).context("请输入完整的 RSS 地址")?;
    ensure!(allowed_url(&url), "仅支持不含账号密码的 HTTP/HTTPS 地址");
    url.set_fragment(None);
    Ok(url)
}

fn parse(xml: &str, base: &Url) -> Result<Vec<Article>> {
    let document = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 75_000,
            ..Default::default()
        },
    )
    .context("无法解析 RSS/Atom XML")?;
    let root = document.root_element();
    let root_url = |node: roxmltree::Node<'_, '_>, base: &Url| {
        node.attribute(("http://www.w3.org/XML/1998/namespace", "base"))
            .and_then(|value| base.join(value).ok())
            .unwrap_or_else(|| base.clone())
    };
    let atom = root.has_tag_name("feed");
    let channel = if root.has_tag_name("rss") {
        root.children()
            .find(|node| node.has_tag_name("channel"))
            .context("RSS 缺少 channel")?
    } else {
        ensure!(atom || root.has_tag_name("RDF"), "不是 RSS 或 Atom 订阅源");
        root
    };
    let base = root_url(root, base);
    let base = if channel != root {
        root_url(channel, &base)
    } else {
        base
    };
    let mut seen = HashSet::new();
    Ok(channel
        .children()
        .filter(|node| node.has_tag_name(if atom { "entry" } else { "item" }))
        .filter_map(|node| {
            let title = node.children().find(|child| child.has_tag_name("title"))?;
            let title: String = title
                .descendants()
                .filter(|child| child.is_text())
                .filter_map(|child| child.text())
                .collect();
            let title = if title.contains('<') {
                crate::html_text::extract(&title)
            } else {
                title
            };
            let title: String = title
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(220)
                .collect();
            let link = node.children().find(|child| {
                child.has_tag_name("link")
                    && (!atom || child.attribute("rel").is_none_or(|rel| rel == "alternate"))
            })?;
            let raw = if atom {
                link.attribute("href")?
            } else {
                link.text()?
            }
            .trim();
            let link_base = root_url(link, &root_url(node, &base));
            let url = link_base.join(raw).ok()?;
            if raw.is_empty() || title.is_empty() || !allowed_url(&url) || !seen.insert(url.clone())
            {
                return None;
            }
            Some(Article {
                title,
                url: url.into(),
                read: false,
            })
        })
        .take(MAX_ARTICLES)
        .collect())
}

fn client() -> Result<Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(Client::builder()
        .user_agent(concat!(
            "EryFlow/",
            env!("CARGO_PKG_VERSION"),
            " RSS reader"
        ))
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let downgrade = attempt
                .previous()
                .last()
                .is_some_and(|last| last.scheme() == "https" && attempt.url().scheme() != "https");
            if attempt.previous().len() >= 5 || !allowed_url(attempt.url()) || downgrade {
                attempt.error("RSS 重定向被拒绝")
            } else {
                attempt.follow()
            }
        }))
        .build()?)
}

async fn fetch(client: Client, url: &str) -> Result<Vec<Article>> {
    let mut response = client
        .get(subscription(url)?)
        .header(
            reqwest::header::ACCEPT,
            "application/rss+xml,application/atom+xml,application/xml,text/xml,*/*;q=0.2",
        )
        .send()
        .await
        .context("连接订阅源失败")?
        .error_for_status()?;
    let base = response.url().clone();
    ensure!(
        response.content_length().unwrap_or(0) <= MAX_FEED_BYTES as u64,
        "订阅源超过 2 MiB"
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= MAX_FEED_BYTES - body.len(),
            "订阅源超过 2 MiB"
        );
        body.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&body).context("订阅源不是 UTF-8 编码")?;
    parse(text.trim_start_matches('\u{feff}'), &base)
}

type FeedResult = (String, Result<Vec<Article>>);

fn refresh(urls: Vec<String>) -> Result<Vec<FeedResult>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            let client = client()?;
            let mut pending = tokio::task::JoinSet::new();
            for url in urls {
                let client = client.clone();
                pending.spawn(async move {
                    let result = fetch(client, &url).await;
                    (url, result)
                });
            }
            let mut results = Vec::new();
            while let Some(result) = pending.join_next().await {
                results.push(result?);
            }
            Ok(results)
        })
}

pub struct Panel {
    path: PathBuf,
    state: Option<State>,
    error: String,
    feed_errors: HashMap<String, String>,
    next_refresh: Instant,
    pending: Option<mpsc::Receiver<Result<Vec<FeedResult>>>>,
    open: bool,
    focus: bool,
    settings_open: bool,
    category: Category,
    new_name: String,
    new_url: String,
}

impl Panel {
    pub fn new(directory: &Path) -> Self {
        let path = directory.join("pet-news.json");
        let (state, error) = match config::load(&path) {
            Ok(state) => (Some(state), String::new()),
            Err(error) => (None, format!("无法读取小报设置，原文件未覆盖：{error:#}")),
        };
        Self {
            path,
            state,
            error,
            feed_errors: HashMap::new(),
            next_refresh: Instant::now(),
            pending: None,
            open: false,
            focus: false,
            settings_open: false,
            category: Category::Tech,
            new_name: String::new(),
            new_url: String::new(),
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.focus = true;
    }

    pub fn unread(&self) -> usize {
        self.state
            .as_ref()
            .filter(|state| state.enabled)
            .map_or(0, |state| {
                state
                    .sources
                    .iter()
                    .filter(|source| source.enabled)
                    .flat_map(|source| &source.articles)
                    .filter(|article| !article.read)
                    .count()
            })
    }

    fn commit(&mut self, state: State) -> bool {
        match config::save(&self.path, &state) {
            Ok(()) => {
                self.state = Some(state);
                self.error.clear();
                true
            }
            Err(error) => {
                self.error = format!("无法保存小报：{error:#}");
                false
            }
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        if let Some(pending) = &self.pending {
            let result = match pending.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(anyhow::anyhow!("小报后台任务意外退出"))
                }
                Err(mpsc::TryRecvError::Empty) => return,
            };
            self.pending = None;
            if let Some(mut state) = self.state.clone().filter(|state| state.enabled) {
                match result {
                    Ok(results) => {
                        for (url, result) in results {
                            if let Some(source) = state
                                .sources
                                .iter_mut()
                                .find(|source| source.enabled && source.url == url)
                            {
                                match result {
                                    Ok(articles) => {
                                        self.feed_errors.remove(&url);
                                        source.merge(articles);
                                    }
                                    Err(error) => {
                                        self.feed_errors.insert(url, format!("{error:#}"));
                                    }
                                }
                            }
                        }
                        self.commit(state);
                    }
                    Err(error) => self.error = format!("小报刷新失败：{error:#}"),
                }
            }
        }
        if Instant::now() < self.next_refresh {
            return;
        }
        let Some(state) = self.state.as_ref().filter(|state| state.enabled) else {
            return;
        };
        let urls: Vec<_> = state
            .sources
            .iter()
            .filter(|source| source.enabled)
            .map(|source| source.url.clone())
            .collect();
        if urls.is_empty() {
            return;
        }
        self.next_refresh = Instant::now() + REFRESH_INTERVAL;
        let (sender, receiver) = mpsc::channel();
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("pet-news".into())
            .spawn(move || {
                let _ = sender.send(refresh(urls));
                wake.request_repaint_of(ViewportId::ROOT);
            }) {
            Ok(_) => self.pending = Some(receiver),
            Err(error) => self.error = format!("无法启动小报刷新：{error}"),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let builder = ViewportBuilder::default()
            .with_title("EryFlow · 宠物小报")
            .with_inner_size([520.0, 560.0])
            .with_min_inner_size([395.0, 335.0])
            .with_taskbar(false);
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("eryflow-pet-news"),
            builder,
            |ctx, class| {
                if class == egui::ViewportClass::Embedded {
                    let mut open = self.open;
                    egui::Window::new("宠物小报")
                        .open(&mut open)
                        .show(ctx, |ui| self.contents(ui));
                    self.open = open;
                } else if ctx.input(|input| {
                    input.viewport().close_requested() || input.key_pressed(egui::Key::Escape)
                }) {
                    self.open = false;
                } else {
                    if std::mem::take(&mut self.focus) {
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                    }
                    egui::CentralPanel::default().show(ctx, |ui| self.contents(ui));
                }
            },
        );
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        ui.heading("宠物小报");
        if !self.error.is_empty() {
            ui.colored_label(Color32::LIGHT_RED, &self.error);
        }
        let Some(state) = &self.state else {
            return;
        };
        let mut enabled = state.enabled;
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut enabled, "启用 RSS 小报");
            if ui
                .selectable_label(self.settings_open, "订阅管理")
                .clicked()
            {
                self.settings_open = !self.settings_open;
            }
        });
        if enabled != state.enabled {
            let mut updated = state.clone();
            updated.enabled = enabled;
            if self.commit(updated) {
                self.next_refresh = Instant::now();
            }
            return;
        }
        if !enabled {
            ui.weak("默认不联网；开启后每 30 分钟读取已启用的订阅源，不弹窗或出声。");
        }
        ui.separator();
        if self.settings_open {
            self.subscriptions(ui);
            return;
        }
        if !enabled {
            ui.label("内置技术资讯和社会热点，可在订阅管理选择来源。");
            return;
        }
        self.headlines(ui);
    }

    fn subscriptions(&mut self, ui: &mut egui::Ui) {
        let Some(mut updated) = self.state.clone() else {
            return;
        };
        let mut changed = false;
        let mut removed = None;
        ui.weak("每个来源可单独关闭。支持 UTF-8 的 RSS 或 Atom 地址。");
        ui.add(
            egui::TextEdit::singleline(&mut self.new_name)
                .hint_text("自定义来源名称")
                .char_limit(40),
        );
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.new_url)
                    .hint_text("https://…（RSS 或 Atom 地址）")
                    .desired_width((ui.available_width() - 62.0).max(160.0))
                    .char_limit(MAX_URL),
            );
            if ui.button("添加").clicked() {
                let add = (|| -> Result<Source> {
                    let url = subscription(&self.new_url)?.to_string();
                    let name = self.new_name.trim();
                    ensure!(!name.is_empty(), "请输入来源名称");
                    ensure!(
                        updated.sources.len() < MAX_SOURCES,
                        "最多保留 {MAX_SOURCES} 个订阅源"
                    );
                    ensure!(
                        !updated.sources.iter().any(|source| source.url == url),
                        "这个订阅源已经添加"
                    );
                    Ok(Source {
                        name: name.into(),
                        url,
                        category: Category::Custom,
                        enabled: true,
                        articles: Vec::new(),
                    })
                })();
                match add {
                    Ok(source) => {
                        updated.sources.push(source);
                        if self.commit(updated.clone()) {
                            self.new_name.clear();
                            self.new_url.clear();
                            self.category = Category::Custom;
                            self.next_refresh = Instant::now();
                        } else if let Some(previous) = &self.state {
                            updated = previous.clone();
                        }
                    }
                    Err(error) => self.error = error.to_string(),
                }
            }
        });
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (index, source) in updated.sources.iter_mut().enumerate() {
                ui.push_id(index, |ui| {
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            changed |= ui.checkbox(&mut source.enabled, &source.name).changed();
                            ui.weak(source.category.label());
                            if source.category == Category::Custom
                                && ui.small_button("移除").clicked()
                            {
                                removed = Some(index);
                            }
                        });
                        ui.weak(&source.url);
                        if let Some(error) = self.feed_errors.get(&source.url) {
                            ui.colored_label(Color32::LIGHT_RED, error);
                        }
                    });
                });
            }
        });
        if let Some(index) = removed {
            updated.sources.remove(index);
            changed = true;
        }
        if changed && self.commit(updated) {
            self.next_refresh = Instant::now();
        }
    }

    fn headlines(&mut self, ui: &mut egui::Ui) {
        let unread = self.unread();
        let Some(state) = &self.state else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            for category in [Category::Tech, Category::Society, Category::Custom] {
                ui.selectable_value(&mut self.category, category, category.label());
            }
        });
        let mark_all = ui
            .horizontal_wrapped(|ui| {
                let busy = self.pending.is_some();
                if ui
                    .add_enabled(!busy, egui::Button::new("立即刷新"))
                    .clicked()
                {
                    self.next_refresh = Instant::now();
                }
                let mark_all = ui
                    .add_enabled(unread > 0, egui::Button::new("全部标为已读"))
                    .clicked();
                ui.weak(if busy {
                    "正在取报…".into()
                } else {
                    format!("{unread} 条未读")
                });
                mark_all
            })
            .inner;
        let mut opened = None;
        egui::ScrollArea::vertical()
            .id_salt("news-headlines")
            .show(ui, |ui| {
                let mut any = false;
                for (source_index, source) in state
                    .sources
                    .iter()
                    .enumerate()
                    .filter(|(_, source)| source.enabled && source.category == self.category)
                {
                    any = true;
                    ui.group(|ui| {
                        ui.strong(&source.name);
                        if let Some(error) = self.feed_errors.get(&source.url) {
                            ui.colored_label(Color32::LIGHT_RED, format!("刷新失败：{error}"));
                        }
                        if source.articles.is_empty() {
                            ui.weak("暂时没有标题。");
                        }
                        for (index, article) in source.articles.iter().enumerate() {
                            let label = if article.read {
                                article.title.clone()
                            } else {
                                format!("●  {}", article.title)
                            };
                            if ui.link(label).clicked() && subscription(&article.url).is_ok() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&article.url));
                                opened = Some((source_index, index));
                            }
                        }
                    });
                }
                if !any {
                    ui.weak("这个分类没有启用的来源，可在订阅管理添加或开启。");
                }
            });
        if mark_all || opened.is_some() {
            let mut updated = state.clone();
            if mark_all {
                for article in updated
                    .sources
                    .iter_mut()
                    .filter(|source| source.enabled)
                    .flat_map(|source| &mut source.articles)
                {
                    article.read = true;
                }
            } else if let Some((source, article)) = opened {
                updated.sources[source].articles[article].read = true;
            }
            self.commit(updated);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2ex_is_a_tech_preset_and_parses_atom_alternate_links() -> Result<()> {
        let state = State::default();
        assert!(!state.enabled);
        let v2ex = state
            .sources
            .iter()
            .find(|source| source.name.contains("V2EX"))
            .unwrap();
        assert!(v2ex.enabled && v2ex.category == Category::Tech);
        assert_eq!(v2ex.url, "https://www.v2ex.com/feed/tab/tech.xml");
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom" xml:base="https://www.v2ex.com/">
          <entry><title>技术 &amp; 分享</title><link rel="self" href="entry.xml"/>
            <link rel="alternate" href="/t/123"/></entry>
          <entry><title>Duplicate</title><link href="/t/123"/></entry>
          <entry><title>Not a web link</title><link href="file:///example"/></entry>
        </feed>"#;
        let articles = parse(atom, &subscription(&v2ex.url)?)?;
        assert_eq!(articles.len(), 1);
        assert_eq!(articles[0].title, "技术 & 分享");
        assert_eq!(articles[0].url, "https://www.v2ex.com/t/123");
        assert!(!articles[0].read);
        Ok(())
    }

    #[test]
    fn rss_refresh_preserves_read_articles_and_rejects_doctype() -> Result<()> {
        let mut state = State::default();
        let source = &mut state.sources[0];
        let base = subscription(&source.url)?;
        let rss = r#"<rss version="2.0"><channel><item><title><![CDATA[<b>新文章</b>]]></title>
            <link>/article/7</link></item></channel></rss>"#;
        source.merge(parse(rss, &base)?);
        assert_eq!(source.articles[0].title, "新文章");
        source.articles[0].read = true;
        source.merge(parse(rss, &base)?);
        assert!(source.articles[0].read);
        assert!(parse("<!DOCTYPE rss><rss><channel/></rss>", &base).is_err());
        assert!(parse("<html/>", &base).is_err());
        assert!(subscription("https://user:password@example.com/feed").is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires network access to the public RSS/Atom sources"]
    fn live_presets_return_headlines() -> Result<()> {
        let sources = PRESETS.iter().map(|(_, url, _)| (*url).into()).collect();
        for (url, result) in refresh(sources)? {
            let articles = result.with_context(|| url.clone())?;
            ensure!(!articles.is_empty(), "{url} did not return headlines");
            println!("{url}: {} headlines", articles.len());
        }
        Ok(())
    }
}
