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
    #[cfg(windows)]
    _job: EngineJob,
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
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(windows)]
        let job = EngineJob::new()?;
        let mut child = command
            .spawn()
            .with_context(|| format!("无法启动内置键鼠引擎：{}", executable.display()))?;
        #[cfg(windows)]
        if let Err(error) = job.assign(&child) {
            // The engine may have exited before assignment. Preserve its startup diagnostics.
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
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
        Ok(Self {
            child,
            #[cfg(windows)]
            _job: job,
            logs,
        })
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

#[cfg(windows)]
struct EngineJob(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl EngineJob {
    fn new() -> Result<Self> {
        use std::{io, os::windows::io::FromRawHandle, ptr};
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // The unnamed, non-inheritable job closes when EryFlow exits, including after a crash.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error()).context("无法创建键鼠引擎的进程组");
        }
        let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("无法设置键鼠引擎随 EryFlow 退出");
        }
        Ok(Self(handle))
    }

    fn assign(&self, child: &Child) -> Result<()> {
        use std::{io, os::windows::io::AsRawHandle};
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error()).context("无法关联内置键鼠引擎的进程");
        }
        Ok(())
    }
}

#[cfg(all(windows, test))]
#[test]
fn closing_engine_job_terminates_child() -> Result<()> {
    use std::os::windows::{io::AsRawHandle, process::CommandExt};
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
    };

    let job = EngineJob::new()?;
    let mut child = Command::new("cmd.exe")
        .args(["/d", "/c", "pause"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let assigned = job.assign(&child);
    let running = child.try_wait();
    drop(job);
    let stopped = unsafe { WaitForSingleObject(child.as_raw_handle(), 3000) } == WAIT_OBJECT_0;
    if !stopped {
        let _ = child.kill();
    }
    let _ = child.wait();
    assigned?;
    ensure!(running?.is_none(), "测试子进程提前退出");
    ensure!(stopped, "关闭进程组后测试子进程仍在运行");
    Ok(())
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
