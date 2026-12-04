use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, states::RawKind,
};

#[derive(Default)]
struct Text {
    body: String,
    hidden: Vec<html5ever::LocalName>,
}

impl TokenSink for Text {
    type Handle = ();

    fn process_token(&mut self, token: Token, _: u64) -> TokenSinkResult<()> {
        match token {
            Token::CharacterTokens(text) if self.hidden.is_empty() => self.body.push_str(&text),
            Token::TagToken(tag) => {
                let name = tag.name.as_ref();
                if matches!(name, "style" | "script" | "head" | "template") {
                    if tag.kind == TagKind::StartTag {
                        self.hidden.push(tag.name.clone());
                        if matches!(name, "style" | "script") {
                            return TokenSinkResult::RawData(RawKind::Rawtext);
                        }
                    } else if self.hidden.last() == Some(&tag.name) {
                        self.hidden.pop();
                    }
                } else if self.hidden.is_empty() {
                    if matches!(
                        name,
                        "br" | "p"
                            | "div"
                            | "li"
                            | "tr"
                            | "pre"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                    ) {
                        if !self.body.is_empty() && (name == "br" || !self.body.ends_with('\n')) {
                            self.body.push('\n');
                        }
                    } else if name == "img"
                        && let Some(alt) = tag
                            .attrs
                            .iter()
                            .find(|attr| attr.name.local.as_ref() == "alt")
                    {
                        self.body.push_str(&alt.value);
                    } else if matches!(name, "td" | "th")
                        && tag.kind == TagKind::StartTag
                        && !self.body.is_empty()
                        && !self.body.ends_with('\n')
                    {
                        self.body.push('\t');
                    }
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

pub fn extract(html: &str) -> String {
    extract_fragment(fragment(html))
}

pub fn summary(html: &str) -> String {
    let fragment = fragment(html);
    let prefix = &fragment[..fragment.floor_char_boundary(16 * 1024)];
    let body: String = extract_fragment(prefix)
        .split_whitespace()
        .flat_map(|word| word.chars().chain([' ']))
        .take(94)
        .collect();
    if body.is_empty() {
        "HTML · 悬停预览".into()
    } else {
        body.trim_end().into()
    }
}

fn fragment(html: &str) -> &str {
    html.split_once("<!--StartFragment-->")
        .and_then(|(_, rest)| rest.split_once("<!--EndFragment-->"))
        .map_or(html, |(body, _)| body)
}

fn extract_fragment(fragment: &str) -> String {
    let mut input = BufferQueue::default();
    input.push_back(fragment.into());
    let mut parser = Tokenizer::new(Text::default(), Default::default());
    let _ = parser.feed(&mut input);
    parser.end();
    parser.sink.body.trim_matches('\n').to_owned()
}

#[test]
fn html_clipboard_plain_text() {
    assert_eq!(
        extract("<head><style>.x{}</style></head><div>中文 &amp; <b>text</b><br>下一行</div>"),
        "中文 & text\n下一行"
    );
    assert_eq!(
        extract("before<!--StartFragment--><pre>  a &lt; b</pre><!--EndFragment-->after"),
        "  a < b"
    );
    assert_eq!(
        extract("<script>if (a < b) alert(1)</script><img alt='图像说明'>"),
        "图像说明"
    );
    assert_eq!(extract("<style>p{}</style><img src='example.png'>"), "");
}

#[test]
fn html_list_summary_uses_readable_text() {
    assert_eq!(
        summary(
            "<html><!--StartFragment--><div>标题<br><b>正文</b> &amp; 引用</div><!--EndFragment--></html>"
        ),
        "标题 正文 & 引用"
    );
    assert_eq!(
        summary("<style>p{}</style><img src='image.png'>"),
        "HTML · 悬停预览"
    );
    assert_eq!(
        summary(&format!("<p>{}</p>", "中".repeat(6000))),
        "中".repeat(94)
    );
}
