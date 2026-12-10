use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use eframe::egui;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub const MAX_INPUT: usize = 128 * 1024;
const MAX_OUTPUT: usize = 512 * 1024;

fn url_encode(input: &str) -> String {
    const COMPONENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    utf8_percent_encode(input, COMPONENT).to_string()
}

fn url_decode(input: &str) -> Result<String> {
    for (index, byte) in input.bytes().enumerate() {
        if byte == b'%' {
            ensure!(
                input
                    .as_bytes()
                    .get(index + 1..index + 3)
                    .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)),
                "百分号编码不完整或无效"
            );
        }
    }
    Ok(percent_decode_str(input)
        .decode_utf8()
        .context("解码后不是有效的 UTF-8")?
        .into_owned())
}

type Params = Vec<(String, String)>;

fn parameters(input: &str) -> Result<Params> {
    input
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Ok((
                url_decode(&key.replace('+', " "))?,
                url_decode(&value.replace('+', " "))?,
            ))
        })
        .collect()
}

struct Http {
    summary: String,
    path: String,
    query: Params,
    form: Params,
    json: Params,
    body: Option<String>,
}

#[derive(Default)]
struct Request {
    method: String,
    target: String,
    mime: String,
    data: Option<String>,
    get: bool,
}

fn http(input: &str) -> Result<Http> {
    let input = input.trim_start();
    let request = if input.split_whitespace().next() == Some("curl") {
        curl_parts(input)?
    } else if input.trim_end().chars().any(char::is_whitespace) {
        raw_http_parts(input)?
    } else {
        Request {
            target: input.trim_end().into(),
            ..Default::default()
        }
    };
    let (origin, path, query) = split_http_target(&request.target)?;
    let mut query = parameters(query)?;
    let mut form = Vec::new();
    let mut json = Vec::new();
    let mut body = None;
    if let Some(data) = request.data {
        let mime = request
            .mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if request.get {
            query.extend(parameters(&data)?);
        } else if mime == "application/x-www-form-urlencoded" {
            form = parameters(&data)?;
        } else if mime == "application/json" || mime.ends_with("+json") {
            body = Some(format_json(&data, true).context("请求体不是可格式化的 JSON")?);
            if let Ok(fields) = serde_json::from_str::<BTreeMap<String, &RawValue>>(&data) {
                json = fields
                    .into_iter()
                    .map(|(key, value)| (key, value.get().to_owned()))
                    .collect();
            }
        } else {
            body = Some(data);
        }
    }
    Ok(Http {
        summary: format!("{} {origin}{path}", request.method)
            .trim_start()
            .to_owned(),
        path,
        query,
        form,
        json,
        body,
    })
}

fn split_http_target(target: &str) -> Result<(String, String, &str)> {
    let target = target.split('#').next().unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path.starts_with('/') && !path.starts_with("//") {
        return Ok((String::new(), path.to_owned(), query));
    }
    let url = url::Url::parse(path).map_err(|_| anyhow::anyhow!("无法解析 HTTP(S) URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host().is_some(),
        "仅支持 HTTP(S) URL"
    );
    Ok((
        url.origin().ascii_serialization(),
        url.path().to_owned(),
        query,
    ))
}

fn raw_http_parts(input: &str) -> Result<Request> {
    let (head, body) = input
        .split_once("\r\n\r\n")
        .or_else(|| input.split_once("\n\n"))
        .map_or((input, None), |(head, body)| (head, Some(body)));
    let mut lines = head.trim_end_matches(['\n', '\r']).lines();
    let mut line = lines.next().unwrap_or_default().split_ascii_whitespace();
    let method = line.next().unwrap_or_default();
    let target = line.next().unwrap_or_default();
    ensure!(
        !target.is_empty()
            && !method.is_empty()
            && method
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'-')
            && line.next().is_none_or(|version| matches!(
                version,
                "HTTP/1.0" | "HTTP/1.1" | "HTTP/2" | "HTTP/2.0" | "HTTP/3" | "HTTP/3.0"
            ))
            && line.next().is_none(),
        "请输入 URL、HTTP 请求文本或 Bash 风格的 curl 命令"
    );
    let mut mime = String::new();
    for header in lines {
        let (name, value) = header.split_once(':').context("请求头缺少冒号")?;
        if name.eq_ignore_ascii_case("content-type") {
            mime = value.trim().into();
        }
    }
    Ok(Request {
        method: method.into(),
        target: target.into(),
        mime,
        data: body.filter(|body| !body.is_empty()).map(str::to_owned),
        get: false,
    })
}

fn fold_curl_lines(input: &str) -> String {
    let mut chars = input.chars().peekable();
    let mut result = String::with_capacity(input.len());
    let mut quote = None;
    while let Some(character) = chars.next() {
        match character {
            '\\' if quote != Some('\'') => match chars.next() {
                Some('\n') => {}
                Some('\r') if chars.next_if_eq(&'\n').is_some() => {}
                next => {
                    result.push(character);
                    result.extend(next);
                }
            },
            '\'' | '"' if quote.is_none() || quote == Some(character) => {
                quote = if quote.is_none() {
                    Some(character)
                } else {
                    None
                };
                result.push(character);
            }
            _ => result.push(character),
        }
    }
    result
}

fn curl_parts(input: &str) -> Result<Request> {
    let normalized = fold_curl_lines(input);
    let args = shlex::split(&normalized).context("curl 参数引号或转义符不完整")?;
    let mut args = args.iter().skip(1).map(String::as_str);
    let mut request = Request::default();
    let mut data = Vec::new();
    let mut json = false;
    let mut head = false;
    while let Some(argument) = args.next() {
        let (option, inline) = if argument.starts_with("--") {
            argument
                .split_once('=')
                .map_or((argument, None), |(option, value)| (option, Some(value)))
        } else if argument.len() > 2
            && ["-X", "-H", "-d", "-b", "-A", "-e"]
                .iter()
                .any(|prefix| argument.starts_with(prefix))
        {
            (&argument[..2], Some(&argument[2..]))
        } else {
            (argument, None)
        };
        let mut value = || inline.or_else(|| args.next()).context("curl 选项缺少参数");
        match option {
            "-X" | "--request" => request.method = value()?.into(),
            "-H" | "--header" => {
                let header = value()?;
                ensure!(!header.starts_with('@'), "不读取 curl 引用的文件");
                if let Some((name, content)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-type")
                {
                    request.mime = content.trim().into();
                }
            }
            "-b" | "--cookie" | "-A" | "--user-agent" | "-e" | "--referer" => {
                value()?;
            }
            "-d" | "--data" | "--data-ascii" | "--data-raw" | "--data-binary"
            | "--data-urlencode" | "--json" => {
                let item = value()?;
                ensure!(
                    option == "--data-raw" || !item.starts_with('@'),
                    "不读取 curl 引用的文件"
                );
                ensure!(
                    data.is_empty() || json == (option == "--json"),
                    "不支持混用 curl 的 --json 和 --data 选项"
                );
                json = option == "--json";
                let item = if option == "--data-urlencode" {
                    if let Some((name, content)) = item.split_once('=') {
                        let encoded = url_encode(content);
                        if name.is_empty() {
                            encoded
                        } else {
                            format!("{name}={encoded}")
                        }
                    } else {
                        ensure!(!item.contains('@'), "不读取 curl 引用的文件");
                        url_encode(item)
                    }
                } else {
                    item.to_owned()
                };
                data.push(item);
            }
            "-G" | "--get" if inline.is_none() => request.get = true,
            "-I" | "--head" if inline.is_none() => head = true,
            "-k" | "--insecure" | "-L" | "--location" | "-s" | "--silent" | "-S"
            | "--show-error" | "-v" | "--verbose" | "--compressed" | "--globoff"
                if inline.is_none() => {}
            "--url" => set_target(&mut request, value()?)?,
            _ if argument.starts_with('-') => {
                bail!("包含不支持的 curl 选项；可改为粘贴 URL 或原始 HTTP 请求")
            }
            _ => set_target(&mut request, argument)?,
        }
    }
    ensure!(!request.target.is_empty(), "curl 命令没有 HTTP(S) URL");
    if !data.is_empty() {
        request.data = Some(data.join(if json { "" } else { "&" }));
        if request.mime.is_empty() {
            request.mime = if json {
                "application/json"
            } else {
                "application/x-www-form-urlencoded"
            }
            .into();
        }
    }
    if request.method.is_empty() {
        request.method = if head {
            "HEAD"
        } else if request.get || data.is_empty() {
            "GET"
        } else {
            "POST"
        }
        .into();
    }
    Ok(request)
}

fn set_target(request: &mut Request, target: &str) -> Result<()> {
    ensure!(request.target.is_empty(), "一次只能解析一个 curl 请求");
    ensure!(
        !target.chars().any(char::is_whitespace),
        "curl URL 包含空白字符"
    );
    request.target = target.into();
    Ok(())
}

struct Jwt {
    header: String,
    payload: String,
    times: Vec<(&'static str, String)>,
}

fn jwt(input: &str) -> Result<Jwt> {
    let input = input.trim();
    let input = if let Some((name, value)) = input.split_once(':')
        && name.eq_ignore_ascii_case("authorization")
    {
        value.trim_start()
    } else {
        input
    };
    let token = if let Some((scheme, token)) = input.split_once(char::is_whitespace)
        && scheme.eq_ignore_ascii_case("bearer")
    {
        token.trim()
    } else {
        input
    };
    let parts: Vec<_> = token.splitn(6, '.').collect();
    ensure!(parts.len() != 5, "加密 JWT（JWE）无法直接解码");
    let &[header, payload, signature] = parts.as_slice() else {
        bail!("JWT 应有三段，可带 Bearer 前缀");
    };
    ensure!(
        URL_SAFE_NO_PAD.decode(signature).is_ok(),
        "JWT 签名段不是有效的 Base64URL"
    );
    let decode = |part: &str, label: &str| -> Result<(String, Value)> {
        let bytes = URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| anyhow::anyhow!("JWT {label} 不是有效的 Base64URL"))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| anyhow::anyhow!("JWT {label} 不是有效的 UTF-8"))?;
        let value = serde_json::from_str::<Value>(&text)
            .map_err(|_| anyhow::anyhow!("JWT {label} 不是有效的 JSON"))?;
        ensure!(value.is_object(), "JWT {label} 必须是 JSON 对象");
        Ok((format_json(&text, true)?, value))
    };
    let (header, _) = decode(header, "Header")?;
    let (payload, claims) = decode(payload, "Payload")?;
    let times = ["iat", "nbf", "exp"]
        .into_iter()
        .filter_map(|key| {
            let claim = claims.get(key)?;
            let date = if let Some(seconds) = claim.as_i64() {
                OffsetDateTime::from_unix_timestamp(seconds).ok()?
            } else {
                let seconds = claim.as_f64()?;
                OffsetDateTime::from_unix_timestamp_nanos(
                    (seconds * 1_000_000_000.0).round() as i128
                )
                .ok()?
            };
            Some((key, date.format(&Rfc3339).ok()?))
        })
        .collect();
    Ok(Jwt {
        header,
        payload,
        times,
    })
}

fn format_json(input: &str, pretty: bool) -> Result<String> {
    serde_json::from_str::<&RawValue>(input).map_err(|error| {
        anyhow::anyhow!(
            "JSON 格式无效（第 {} 行，第 {} 列）",
            error.line(),
            error.column()
        )
    })?;
    let mut output = String::with_capacity(input.len());
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = '\0';
    for character in input.chars() {
        if quoted {
            output.push(character);
            if !escaped && character == '"' {
                quoted = false;
            }
            escaped = !escaped && character == '\\';
        } else if !matches!(character, ' ' | '\t' | '\r' | '\n') {
            let closing = matches!(character, '}' | ']');
            if closing {
                depth -= 1;
            }
            if pretty
                && ((closing && !matches!(previous, '{' | '['))
                    || (!closing && matches!(previous, '{' | '[' | ',')))
            {
                ensure!(
                    output.len() + depth * 2 < MAX_OUTPUT,
                    "格式化结果超过 512 KiB"
                );
                output.push('\n');
                output.extend(std::iter::repeat_n(' ', depth * 2));
            }
            output.push(character);
            if pretty && character == ':' {
                output.push(' ');
            }
            if matches!(character, '{' | '[') {
                depth += 1;
            }
            quoted = character == '"';
            previous = character;
        }
    }
    ensure!(output.len() <= MAX_OUTPUT, "格式化结果超过 512 KiB");
    Ok(output)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tool {
    #[default]
    Http,
    Jwt,
    Json,
    Url,
}

enum Output {
    Http(Http),
    Jwt(Jwt),
    Text(String),
    UrlDecoded { text: String, path: Option<String> },
}

#[derive(Default)]
pub struct Panel {
    input: String,
    tool: Tool,
    result: Option<Result<Output>>,
}

impl Panel {
    pub fn accepts(clip: &crate::wire::Clip) -> bool {
        clip.kind == crate::wire::ClipKind::Text && clip.data.len() <= MAX_INPUT
    }

    pub fn load(&mut self, clip: &crate::wire::Clip) {
        if !Self::accepts(clip) {
            return;
        }
        let input = String::from_utf8_lossy(&clip.data);
        let text = input.trim_start();
        let first = text.split_whitespace().next().unwrap_or_default();
        self.tool = if text.starts_with(['{', '[']) {
            Tool::Json
        } else if first.eq_ignore_ascii_case("bearer")
            || first.eq_ignore_ascii_case("authorization:")
            || text.starts_with("eyJ")
        {
            Tool::Jwt
        } else {
            Tool::Http
        };
        self.input = input.into_owned();
        self.run(true);
    }

    fn run(&mut self, primary: bool) {
        self.result = Some(if self.input.len() > MAX_INPUT {
            Err(anyhow::anyhow!("输入超过 128 KiB"))
        } else if self.input.trim().is_empty() {
            Err(anyhow::anyhow!("请先粘贴待处理的文本"))
        } else {
            match self.tool {
                Tool::Http => http(&self.input).map(Output::Http),
                Tool::Jwt => jwt(&self.input).map(Output::Jwt),
                Tool::Json => format_json(&self.input, primary).map(Output::Text),
                Tool::Url if primary => Ok(Output::Text(url_encode(&self.input))),
                Tool::Url => url_decode(&self.input).map(|text| Output::UrlDecoded {
                    text,
                    path: split_http_target(self.input.trim())
                        .ok()
                        .map(|(_, path, _)| path),
                }),
            }
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let previous = self.tool;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.tool, Tool::Http, "HTTP 参数");
            ui.selectable_value(&mut self.tool, Tool::Jwt, "JWT");
            ui.selectable_value(&mut self.tool, Tool::Json, "JSON");
            ui.selectable_value(&mut self.tool, Tool::Url, "URL 编解码");
        });
        let hint = match self.tool {
            Tool::Http => "粘贴 URL、原始请求或 Bash 风格的 curl",
            Tool::Jwt => "粘贴 JWT 或 Bearer Token",
            Tool::Json => "粘贴 JSON",
            Tool::Url => "粘贴 URL、参数值或百分号编码文本",
        };
        let changed = egui::ScrollArea::vertical()
            .id_salt("developer-input")
            .max_height(112.0)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.input)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(4)
                        .char_limit(MAX_INPUT)
                        .hint_text(hint),
                )
                .changed()
            })
            .inner;
        if changed || previous != self.tool {
            self.result = None;
        }
        ui.horizontal_wrapped(|ui| {
            let primary = match self.tool {
                Tool::Http => "解析参数",
                Tool::Jwt => "解码 JWT",
                Tool::Json => "格式化",
                Tool::Url => "编码",
            };
            if ui.button(primary).clicked() {
                self.run(true);
            }
            let secondary = match self.tool {
                Tool::Json => Some("压缩"),
                Tool::Url => Some("解码"),
                _ => None,
            };
            if secondary.is_some_and(|label| ui.button(label).clicked()) {
                self.run(false);
            }
            if ui.small_button("清空").clicked() {
                self.input.clear();
                self.result = None;
            }
        });
        ui.weak("仅本机解析；工具的复制按钮不会写入 EryFlow 历史或同步到其他设备。");
        let mut copy = None;
        match self.result.as_ref()? {
            Ok(Output::Http(result)) => {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(preview(&result.summary, 160)).monospace(),
                    )
                    .selectable(false),
                );
                path_result(ui, &result.path, &mut copy);
                if result.query.is_empty() && result.form.is_empty() && result.body.is_none() {
                    ui.weak("未找到请求参数或请求体。");
                }
                parameter_rows(ui, "Query 参数", &result.query, false, &mut copy);
                parameter_rows(ui, "表单参数", &result.form, false, &mut copy);
                parameter_rows(ui, "JSON 字段", &result.json, true, &mut copy);
                if let Some(body) = &result.body {
                    code_result(ui, "请求体", body, &mut copy);
                }
            }
            Ok(Output::Jwt(result)) => {
                ui.weak("仅解码，不校验签名，也不判断令牌是否可用。");
                for (name, date) in &result.times {
                    ui.label(format!("{name}：{date}（UTC）"));
                }
                code_result(ui, "Header", &result.header, &mut copy);
                code_result(ui, "Payload", &result.payload, &mut copy);
            }
            Ok(Output::Text(text)) => code_result(ui, "结果", text, &mut copy),
            Ok(Output::UrlDecoded { text, path }) => {
                if let Some(path) = path {
                    path_result(ui, path, &mut copy);
                }
                code_result(ui, "结果", text, &mut copy);
            }
            Err(error) => {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("{error:#}"));
            }
        }
        copy
    }
}

fn path_result(ui: &mut egui::Ui, path: &str, copy: &mut Option<String>) {
    ui.horizontal(|ui| {
        if ui
            .small_button("复制 Path")
            .on_hover_text("只复制路径，保留百分号编码，不含域名、查询参数和片段")
            .clicked()
        {
            *copy = Some(path.to_owned());
        }
        ui.add(
            egui::Label::new(egui::RichText::new(preview(path, 200)).monospace())
                .truncate()
                .selectable(false),
        );
    });
}

fn preview(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut text: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

fn code_result(ui: &mut egui::Ui, title: &str, value: &str, copy: &mut Option<String>) {
    ui.push_id(title, |ui| {
        ui.horizontal(|ui| {
            ui.strong(title);
            if ui.small_button("复制").clicked() {
                *copy = Some(value.into());
            }
        });
        ui.add(
            egui::Label::new(egui::RichText::new(preview(value, 4096)).monospace())
                .selectable(false),
        );
    });
}

fn parameter_rows(
    ui: &mut egui::Ui,
    title: &str,
    params: &Params,
    json: bool,
    copy: &mut Option<String>,
) {
    if params.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        ui.strong(format!("{title}（{}）", params.len()));
        if !json
            && ui
                .small_button("复制全部")
                .on_hover_text("复制为编码后的 name=value&…")
                .clicked()
        {
            *copy = Some(
                url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(params)
                    .finish(),
            );
        }
    });
    egui::ScrollArea::vertical()
        .id_salt(title)
        .max_height(180.0)
        .show_rows(ui, 24.0, params.len(), |ui, rows| {
            for row in rows {
                let (key, value) = &params[row];
                ui.push_id(row, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !value.is_empty() && (!json || value != "\"\""),
                                egui::Button::new("复制值").small(),
                            )
                            .on_disabled_hover_text("空值可用「复制键值」保留")
                            .clicked()
                        {
                            *copy = Some(if json {
                                serde_json::from_str::<String>(value)
                                    .unwrap_or_else(|_| value.clone())
                            } else {
                                value.clone()
                            });
                        }
                        if ui
                            .small_button("复制键值")
                            .on_hover_text(if json {
                                "复制为单字段 JSON 对象"
                            } else {
                                "复制为编码后的 name=value"
                            })
                            .clicked()
                        {
                            *copy = Some(if json {
                                format!("{{{}:{value}}}", Value::String(key.clone()))
                            } else {
                                url::form_urlencoded::Serializer::new(String::new())
                                    .append_pair(key, value)
                                    .finish()
                            });
                        }
                        let label = format!("{} = {}", preview(key, 120), preview(value, 200));
                        ui.add(
                            egui::Label::new(egui::RichText::new(&label).monospace())
                                .truncate()
                                .selectable(false),
                        )
                        .on_hover_text(label);
                    })
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_query_preserves_duplicate_and_empty_values() -> Result<()> {
        let result = http(
            "https://example.test/search?tag=rust&tag=%E4%B8%AD&hello=a+b&empty=&flag&encoded=a%26b%3Dc#top",
        )?;
        assert_eq!(result.summary, "https://example.test/search");
        assert_eq!(result.path, "/search");
        assert_eq!(
            result.query,
            [
                ("tag", "rust"),
                ("tag", "中"),
                ("hello", "a b"),
                ("empty", ""),
                ("flag", ""),
                ("encoded", "a&b=c")
            ]
            .map(|(key, value)| (key.into(), value.into()))
        );
        assert!(http("https://example.test/?bad=%XZ").is_err());
        Ok(())
    }

    #[test]
    fn copies_only_the_path_and_keeps_encoded_delimiters() -> Result<()> {
        let url = "https://example.test/api/a%2Fb%3Fc%23d?q=x#top";
        let path = "/api/a%2Fb%3Fc%23d";
        assert_eq!(http(url)?.path, path);
        assert_eq!(http("https://example.test?x=1#top")?.path, "/");
        assert_eq!(
            http("GET /api/hello+world?q=x HTTP/1.1")?.path,
            "/api/hello+world"
        );
        assert_eq!(http(&format!("curl '{url}'"))?.path, path);

        let mut panel = Panel {
            input: url.into(),
            tool: Tool::Url,
            ..Default::default()
        };
        panel.run(false);
        assert!(
            matches!(panel.result.as_ref(), Some(Ok(Output::UrlDecoded { text, path: Some(copied) }))
            if copied == path && text == "https://example.test/api/a/b?c#d?q=x#top")
        );
        panel.input = "a%2Fb".into();
        panel.run(false);
        assert!(
            matches!(panel.result.as_ref(), Some(Ok(Output::UrlDecoded { text, path: None })) if text == "a/b")
        );
        Ok(())
    }

    #[test]
    fn curl_parses_browser_style_commands_without_executing_them() -> Result<()> {
        let result = http(
            "curl 'https://example.test/api?type=dev' \\\r\n  -H 'content-type: application/json' \\\n  -H 'authorization: Bearer example' -b 'session=not-displayed' --data-raw '{\"number\":900719925474099312345,\"string\":\"a&b\"}' --compressed",
        )?;
        assert_eq!(result.summary, "POST https://example.test/api");
        assert_eq!(result.query, [("type".into(), "dev".into())]);
        assert_eq!(
            result.json,
            [
                ("number".into(), "900719925474099312345".into()),
                ("string".into(), "\"a&b\"".into())
            ]
        );
        assert_eq!(
            result.body.as_deref(),
            Some("{\n  \"number\": 900719925474099312345,\n  \"string\": \"a&b\"\n}")
        );
        let result = http(
            "curl -G --url=https://example.test/api --data-urlencode 'q=a+b c' -d 'tag=1&tag=2'",
        )?;
        assert_eq!(
            result.query,
            [
                ("q".into(), "a+b c".into()),
                ("tag".into(), "1".into()),
                ("tag".into(), "2".into())
            ]
        );
        assert!(http("curl https://example.test/ -d @data.json").is_err());
        assert!(http("curl https://example.test/ --data-urlencode q@data.txt").is_err());
        assert!(http("curl --config config.txt https://example.test/").is_err());
        assert_eq!(fold_curl_lines("'a\\\nb' \"c\\\nd\""), "'a\\\nb' \"cd\"");
        Ok(())
    }

    #[test]
    fn raw_request_separates_query_and_body() -> Result<()> {
        let result = http(
            "POST /items?foo=query HTTP/1.1\r\nHost: example.test\r\nContent-Type: application/x-www-form-urlencoded; charset=UTF-8\r\n\r\nfoo=body&foo=%2B",
        )?;
        assert_eq!(result.query, [("foo".into(), "query".into())]);
        assert_eq!(
            result.form,
            [("foo".into(), "body".into()), ("foo".into(), "+".into())]
        );
        assert!(result.body.is_none());
        Ok(())
    }

    #[test]
    fn jwt_decodes_bearer_and_formats_numeric_dates() -> Result<()> {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
        let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"测试","iat":0,"nbf":1.25,"exp":60}"#);
        let signature = URL_SAFE_NO_PAD.encode(b"not verified");
        let result = jwt(&format!(
            "Authorization: bEaReR {header}.{payload}.{signature}"
        ))?;
        assert!(result.header.contains("\"alg\": \"HS256\""));
        assert!(result.payload.contains("测试"));
        assert_eq!(
            result.times,
            [
                ("iat", "1970-01-01T00:00:00Z".into()),
                ("nbf", "1970-01-01T00:00:01.25Z".into()),
                ("exp", "1970-01-01T00:01:00Z".into())
            ]
        );
        assert!(jwt("abc.def.ghi.jkl.mno").is_err());
        assert!(jwt(&format!("{header}.e30.invalid+")).is_err());
        Ok(())
    }

    #[test]
    fn json_formatting_changes_whitespace_not_values_or_field_order() -> Result<()> {
        let compact = r#"{"z":{},"a":[],"n":1.234567890123456789e55,"a":"a\\\" b\t"}"#;
        let pretty = format_json(compact, true)?;
        assert!(pretty.contains("\n  \"z\": {},\n  \"a\": [],"));
        assert_eq!(format_json(&pretty, false)?, compact);
        assert!(format_json("{\"a\":]}", true).is_err());
        assert!(format_json(r#"{"a":"\q"}"#, true).is_err());
        Ok(())
    }

    #[test]
    fn url_component_codec_preserves_literal_plus_and_rejects_invalid_utf8() -> Result<()> {
        assert_eq!(url_encode("中 +&~"), "%E4%B8%AD%20%2B%26~");
        assert_eq!(url_decode("a+b%2B%20c")?, "a+b+ c");
        assert!(url_decode("%ff").is_err());
        Ok(())
    }
}
