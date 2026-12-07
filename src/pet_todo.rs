use crate::config::{self, PetSkin};
use anyhow::{Context, Result, ensure};
use eframe::egui::{
    self, Color32, RichText, TextureHandle, TextureOptions, ViewportBuilder, ViewportCommand,
    ViewportId, vec2,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_TASKS: usize = 200;
const MAX_TITLE_CHARS: usize = 160;
const CELEBRATION: Duration = Duration::from_millis(900);

#[derive(Clone, Serialize, Deserialize)]
struct Task {
    title: String,
    done: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Tasks {
    items: Vec<Task>,
}

enum Change {
    Add(String),
    Rename(usize, String),
    SetDone(usize, bool),
    Remove(usize),
}

impl Tasks {
    fn load(path: &Path) -> Result<Self> {
        let tasks: Self = config::load(path)?;
        ensure!(tasks.items.len() <= MAX_TASKS, "待办超过 {MAX_TASKS} 条");
        for task in &tasks.items {
            Self::title(&task.title)?;
        }
        Ok(tasks)
    }

    fn title(value: &str) -> Result<&str> {
        let title = value.trim();
        ensure!(!title.is_empty(), "请输入待办事项");
        ensure!(
            title.chars().count() <= MAX_TITLE_CHARS && !title.contains(['\r', '\n']),
            "待办须为一行，最多 {MAX_TITLE_CHARS} 个字符"
        );
        Ok(title)
    }

    fn apply(&mut self, path: &Path, change: Change) -> Result<bool> {
        let mut updated = self.clone();
        let mut celebration = false;
        match change {
            Change::Add(title) => {
                ensure!(
                    updated.items.len() < MAX_TASKS,
                    "最多保留 {MAX_TASKS} 条待办，请先删除旧事项"
                );
                updated.items.insert(
                    0,
                    Task {
                        title: Self::title(&title)?.into(),
                        done: false,
                    },
                );
            }
            Change::Rename(index, title) => {
                updated.items.get_mut(index).context("待办不存在")?.title =
                    Self::title(&title)?.into();
            }
            Change::SetDone(index, done) => {
                let task = updated.items.get_mut(index).context("待办不存在")?;
                celebration = done && !task.done;
                task.done = done;
            }
            Change::Remove(index) => {
                ensure!(index < updated.items.len(), "待办不存在");
                updated.items.remove(index);
            }
        }
        config::save(path, &updated).context("无法保存宠物待办")?;
        *self = updated;
        Ok(celebration)
    }
}

pub struct Panel {
    path: PathBuf,
    tasks: Option<Tasks>,
    error: String,
    open: bool,
    focus: bool,
    draft: String,
    editing: Option<usize>,
    confirm_remove: Option<usize>,
    celebrated_at: Option<Instant>,
    sprites: Option<(PetSkin, Vec<TextureHandle>)>,
}

impl Panel {
    pub fn new(directory: &Path) -> Self {
        let path = directory.join("pet-todo.json");
        let (tasks, error) = match Tasks::load(&path) {
            Ok(tasks) => (Some(tasks), String::new()),
            Err(error) => (None, format!("读取待办失败，未覆盖原文件：{error:#}")),
        };
        Self {
            path,
            tasks,
            error,
            open: false,
            focus: false,
            draft: String::new(),
            editing: None,
            confirm_remove: None,
            celebrated_at: None,
            sprites: None,
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.focus = true;
    }

    pub fn show(&mut self, ctx: &egui::Context, skin: PetSkin, unread: usize) -> bool {
        if !self.open {
            return false;
        }
        let mut news = false;
        let builder = ViewportBuilder::default()
            .with_title("EryFlow · 宠物待办")
            .with_inner_size([420.0, 450.0])
            .with_min_inner_size([340.0, 300.0])
            .with_taskbar(false)
            .with_active(true);
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("eryflow-pet-todo"),
            builder,
            |ctx, class| {
                if class == egui::ViewportClass::Embedded {
                    let mut open = self.open;
                    egui::Window::new("宠物待办")
                        .open(&mut open)
                        .show(ctx, |ui| news = self.contents(ui, skin, unread));
                    self.open = open;
                    return;
                }
                if ctx.input(|input| {
                    input.viewport().close_requested() || input.key_pressed(egui::Key::Escape)
                }) {
                    self.open = false;
                    return;
                }
                egui::CentralPanel::default()
                    .show(ctx, |ui| news = self.contents(ui, skin, unread));
            },
        );
        if !self.open {
            self.confirm_remove = None;
            self.celebrated_at = None;
        }
        news
    }

    fn contents(&mut self, ui: &mut egui::Ui, skin: PetSkin, unread: usize) -> bool {
        self.header(ui, skin);
        let news = ui
            .link(if unread == 0 {
                "宠物小报 →".into()
            } else {
                format!("宠物小报 · {unread} 条未读 →")
            })
            .clicked();
        if !self.error.is_empty() {
            ui.colored_label(Color32::LIGHT_RED, &self.error);
        }
        let Some(tasks) = &self.tasks else {
            return news;
        };

        let mut change = None;
        ui.horizontal(|ui| {
            let input = ui.add(
                egui::TextEdit::singleline(&mut self.draft)
                    .char_limit(MAX_TITLE_CHARS)
                    .desired_width(
                        (ui.available_width() - if self.editing.is_some() { 110.0 } else { 64.0 })
                            .max(100.0),
                    )
                    .hint_text("记下下一件要做的事…"),
            );
            if std::mem::take(&mut self.focus) {
                input.request_focus();
                ui.ctx().send_viewport_cmd(ViewportCommand::Focus);
            }
            let editing = self.editing;
            let valid = !self.draft.trim().is_empty();
            let submitted = ui
                .add_enabled(
                    valid,
                    egui::Button::new(if editing.is_some() {
                        "保存"
                    } else {
                        "添加"
                    }),
                )
                .clicked()
                || (valid
                    && input.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter)));
            if submitted {
                change = Some(match editing {
                    Some(index) => Change::Rename(index, self.draft.clone()),
                    None => Change::Add(self.draft.clone()),
                });
            }
            if editing.is_some() && ui.small_button("取消").clicked() {
                self.editing = None;
                self.draft.clear();
                self.error.clear();
            }
        });
        ui.separator();
        if tasks.items.is_empty() {
            ui.weak("还没有待办。先写下一件想完成的小事吧。");
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for done in [false, true] {
                    if !tasks.items.iter().any(|task| task.done == done) {
                        continue;
                    }
                    ui.strong(if done { "已完成" } else { "待完成" });
                    for (index, task) in tasks
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, task)| task.done == done)
                    {
                        ui.push_id(index, |ui| {
                            ui.group(|ui| {
                                ui.set_min_width(ui.available_width());
                                let mut checked = task.done;
                                let title = RichText::new(&task.title);
                                if ui
                                    .checkbox(
                                        &mut checked,
                                        if task.done {
                                            title.weak().strikethrough()
                                        } else {
                                            title
                                        },
                                    )
                                    .changed()
                                {
                                    change = Some(Change::SetDone(index, checked));
                                }
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            self.editing.is_none(),
                                            egui::Button::new("编辑").small(),
                                        )
                                        .clicked()
                                    {
                                        self.editing = Some(index);
                                        self.draft.clone_from(&task.title);
                                        self.confirm_remove = None;
                                        self.focus = true;
                                        self.error.clear();
                                    }
                                    if self.confirm_remove == Some(index) {
                                        if ui.small_button("确认删除").clicked() {
                                            change = Some(Change::Remove(index));
                                        }
                                        if ui.small_button("取消").clicked() {
                                            self.confirm_remove = None;
                                        }
                                    } else if ui
                                        .add_enabled(
                                            self.editing.is_none(),
                                            egui::Button::new("删除").small(),
                                        )
                                        .clicked()
                                    {
                                        self.confirm_remove = Some(index);
                                    }
                                });
                            });
                        });
                    }
                }
            });
        if let Some(change) = change {
            let reset_draft = matches!(change, Change::Add(_) | Change::Rename(..));
            let refocus = matches!(change, Change::Add(_));
            if let Some(tasks) = &mut self.tasks {
                match tasks.apply(&self.path, change) {
                    Ok(celebrate) => {
                        self.error.clear();
                        self.confirm_remove = None;
                        if reset_draft {
                            self.draft.clear();
                            self.editing = None;
                            self.focus = refocus;
                        }
                        if celebrate {
                            self.celebrated_at = Some(Instant::now());
                        }
                        ui.ctx().request_repaint();
                    }
                    Err(error) => self.error = format!("{error:#}"),
                }
            }
        }
        news
    }

    fn header(&mut self, ui: &mut egui::Ui, skin: PetSkin) {
        if self
            .sprites
            .as_ref()
            .is_none_or(|(previous, _)| *previous != skin)
        {
            let sprites = (0..=8)
                .map(|reaction| {
                    ui.ctx().load_texture(
                        format!("pet-todo-{skin:?}-{reaction}"),
                        crate::pet::todo_sprite(skin, reaction),
                        TextureOptions::NEAREST,
                    )
                })
                .collect();
            self.sprites = Some((skin, sprites));
        }
        let celebration = self
            .celebrated_at
            .map(|since| since.elapsed())
            .filter(|elapsed| *elapsed < CELEBRATION);
        let frame = celebration.map_or(0, |elapsed| {
            ui.ctx().request_repaint_after(Duration::from_millis(60));
            1 + (elapsed.as_millis() / 110).min(7) as usize
        });
        ui.horizontal(|ui| {
            if let Some((_, sprites)) = &self.sprites {
                ui.image((sprites[frame].id(), vec2(72.0, 48.0)));
            }
            ui.vertical(|ui| {
                ui.heading("宠物待办");
                if let Some(tasks) = &self.tasks {
                    let complete = tasks.items.iter().filter(|task| task.done).count();
                    let total = tasks.items.len();
                    ui.weak(format!(
                        "{} 项待完成 · {} 项已完成",
                        total - complete,
                        complete
                    ));
                    if celebration.is_some() {
                        ui.colored_label(
                            Color32::LIGHT_GREEN,
                            if complete == total {
                                "清单清空啦，歇一会儿吧！"
                            } else {
                                "又完成一项，干得漂亮！"
                            },
                        );
                    } else {
                        ui.weak("仅保存在这台电脑");
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn celebration_has_distinct_pixel_frames_for_all_skins() {
        let cat = crate::pet::todo_sprite(PetSkin::Cat, 0);
        let dog = crate::pet::todo_sprite(PetSkin::Dog, 0);
        let ducks = crate::pet::todo_sprite(PetSkin::Ducks, 0);
        assert_ne!(cat.pixels, dog.pixels);
        assert_ne!(ducks.pixels, dog.pixels);
        for (skin, idle) in [
            (PetSkin::Cat, cat),
            (PetSkin::Dog, dog),
            (PetSkin::Ducks, ducks),
        ] {
            let happy = crate::pet::todo_sprite(skin, 3);
            assert_eq!(happy.size, [72, 48]);
            assert_eq!(happy.pixels[0], Color32::TRANSPARENT);
            assert!(happy.pixels.contains(&Color32::from_rgb(255, 217, 144)));
            assert_ne!(happy.pixels, idle.pixels);
        }
    }

    #[test]
    fn saves_tasks_and_celebrates_only_new_completions() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("pet-todo.json");
        let mut tasks = Tasks::load(&path)?;
        assert!(!tasks.apply(&path, Change::Add("  修复测试  ".into()))?);
        assert_eq!(tasks.items[0].title, "修复测试");
        assert!(tasks.apply(&path, Change::SetDone(0, true))?);
        assert!(!tasks.apply(&path, Change::SetDone(0, true))?);
        let mut tasks = Tasks::load(&path)?;
        assert!(tasks.items[0].done);
        tasks.apply(&path, Change::Rename(0, "检查构建".into()))?;
        assert!(!tasks.apply(&path, Change::SetDone(0, false))?);
        let mut tasks = Tasks::load(&path)?;
        assert_eq!(tasks.items[0].title, "检查构建");
        assert!(!tasks.items[0].done);
        tasks.apply(&path, Change::Remove(0))?;
        assert!(Tasks::load(&path)?.items.is_empty());
        Ok(())
    }

    #[test]
    fn failed_saves_do_not_change_the_list_and_corrupt_files_are_not_overwritten() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("pet-todo.json");
        let mut tasks = Tasks::load(&path)?;
        assert!(tasks.apply(&path, Change::Add("   ".into())).is_err());
        assert!(tasks.apply(&path, Change::Add("换\n行".into())).is_err());
        tasks.apply(&path, Change::Add("保留原纪录".into()))?;
        assert!(
            tasks
                .apply(&path.join("not-a-directory"), Change::SetDone(0, true))
                .is_err()
        );
        assert!(!tasks.items[0].done);
        assert!(!Tasks::load(&path)?.items[0].done);

        std::fs::write(&path, b"invalid JSON")?;
        let panel = Panel::new(directory.path());
        assert!(panel.tasks.is_none());
        assert_eq!(std::fs::read(&path)?, b"invalid JSON");
        Ok(())
    }
}
