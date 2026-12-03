use crate::{
    config::{Role, Settings, atomic_write, normalize_pin},
    identity::Identity,
};
use anyhow::{Context, Result, ensure};
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
};

pub struct Engine {
    child: Child,
    pub logs: mpsc::Receiver<String>,
}

impl Engine {
    pub fn start(settings: &Settings, data: &Path, identity: &Identity) -> Result<Self> {
        let executable = executable()?;
        let directory = data.join("input");
        let trust = directory.join("tls");
        #[cfg(windows)]
        ensure!(
            executable
                .parent()
                .context("引擎目录不完整")?
                .join("settings/Deskflow.conf")
                .is_file(),
            "内置键鼠引擎缺少便携模式配置，请重新解压完整发布包"
        );
        let format_pins = |pins: Vec<String>| {
            pins.into_iter()
                .map(|pin| format!("v2:sha256:{pin}\n"))
                .collect::<String>()
        };
        atomic_write(
            &trust.join("trusted-clients"),
            format_pins(
                settings
                    .peers
                    .iter()
                    .filter_map(|peer| normalize_pin(&peer.fingerprint))
                    .collect(),
            )
            .as_bytes(),
        )?;
        atomic_write(
            &trust.join("trusted-servers"),
            format_pins(
                normalize_pin(&settings.server_fingerprint)
                    .into_iter()
                    .collect(),
            )
            .as_bytes(),
        )?;
        let layout_path = directory.join("layout.conf");
        atomic_write(&layout_path, layout(settings).as_bytes())?;
        let config_path = directory.join("settings.conf");
        let mode = if settings.role == Role::Server {
            "server"
        } else {
            "client"
        };
        let certificate = ini_path(&identity.path)?;
        let layout = ini_path(&layout_path)?;
        let mut general = format!(
            "[core]\ncomputerName={}\nport={}\ninterface={}\nprocessMode=1\n\n[client]\nremoteHost={}\n\n[server]\nexternalConfig=true\nexternalConfigFile={}\nenableClipboard=false\nwin32KeepForeground=false\n\n[security]\ntlsEnabled=true\ncheckPeerFingerprints=true\ncertificate={}\n\n[log]\nlevel=Debug\n",
            settings.name,
            settings.input_port,
            settings.bind,
            if settings.role == Role::Client {
                settings.host.as_str()
            } else {
                ""
            },
            layout,
            certificate
        );
        if settings.role == Role::Server {
            for name in
                std::iter::once(&settings.name).chain(settings.peers.iter().map(|peer| &peer.name))
            {
                general.push_str(&format!("\n[computer_{name}]\nname={name}\n"));
            }
        }
        atomic_write(&config_path, general.as_bytes())?;
        let mut command = Command::new(&executable);
        command
            .arg(mode)
            .arg("--settings")
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("无法启动内置键鼠引擎：{}", executable.display()))?;
        let (send, logs) = mpsc::sync_channel(256);
        fn read(pipe: impl std::io::Read + Send + 'static, send: mpsc::SyncSender<String>) {
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    let _ = send.try_send(line);
                }
            });
        }
        if let Some(pipe) = child.stdout.take() {
            read(pipe, send.clone());
        }
        if let Some(pipe) = child.stderr.take() {
            read(pipe, send);
        }
        Ok(Self { child, logs })
    }

    pub fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)) | Err(_))
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn executable() -> Result<PathBuf> {
    let app = std::env::current_exe()?;
    let root = app.parent().context("无法确定应用目录")?;
    #[cfg(windows)]
    let bundled = root.join("input-engine/deskflow-core.exe");
    #[cfg(target_os = "macos")]
    let bundled = root.join("../Helpers/InputEngine.app/Contents/MacOS/deskflow-core");
    #[cfg(not(any(windows, target_os = "macos")))]
    let bundled = root.join("input-engine/deskflow-core");
    if let Some(override_path) = std::env::var_os("ERYFLOW_ENGINE") {
        let path = PathBuf::from(override_path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "ERYFLOW_ENGINE 必须指向内置引擎的绝对路径"
        );
        return Ok(path);
    }
    ensure!(
        bundled.is_file(),
        "未找到内置键鼠引擎；请使用完整发布包，不要单独移动程序文件"
    );
    Ok(bundled)
}

fn ini_path(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("应用数据路径必须是 UTF-8")?
        .replace('\\', "/");
    ensure!(
        !path.contains(['\n', '\r', '"']),
        "应用数据路径包含不支持的字符"
    );
    Ok(format!("\"{path}\""))
}

pub fn layout(settings: &Settings) -> String {
    let mut nodes = vec![(settings.name.as_str(), 0i32, 0i32)];
    nodes.extend(
        settings
            .peers
            .iter()
            .map(|peer| (peer.name.as_str(), i32::from(peer.x), i32::from(peer.y))),
    );
    let mut layout = String::from("section: links\n");
    for (name, column, row) in &nodes {
        layout.push_str(&format!("    {name}:\n"));
        for (side, dx, dy) in [
            ("left", -1, 0),
            ("right", 1, 0),
            ("up", 0, -1),
            ("down", 0, 1),
        ] {
            if let Some((other, _, _)) = nodes
                .iter()
                .find(|(_, x, y)| *x == column + dx && *y == row + dy)
            {
                layout.push_str(&format!("        {side} = {other}\n"));
            }
        }
    }
    layout.push_str(&format!(
        "end\nsection: options\n    keystroke(Control+Alt+F12) = switchToScreen({})\nend\n",
        settings.name
    ));
    layout
}

pub fn switch_target(log: &str) -> Option<&str> {
    let (_, switching) = log.split_once("switch from \"")?;
    let (_, target) = switching.split_once("\" to \"")?;
    let (target, coordinates) = target.split_once("\" at ")?;
    (!target.is_empty() && coordinates.contains(',')).then_some(target)
}
