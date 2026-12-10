use super::{Binding, Entry, Process, Protocol, is_user_pid, require_same_process};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsStr,
    io,
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub(super) fn bindings(port: Option<u16>) -> Result<Vec<Binding>> {
    let mut results = Vec::new();
    for (protocol, name) in [(Protocol::Tcp, "TCP"), (Protocol::Udp, "UDP")] {
        let mut command = Command::new("/usr/sbin/lsof");
        let selector = port.map_or_else(|| name.to_owned(), |port| format!("{name}:{port}"));
        command.args(["-nP", "-F0pn", "-i", &selector]);
        if protocol == Protocol::Tcp {
            command.arg("-sTCP:LISTEN");
        }
        let output = command.output().context("无法启动系统端口查询工具 lsof")?;
        ensure!(
            output.status.success()
                || (output.status.code() == Some(1) && output.stderr.is_empty()),
            "lsof 未能查询 {name} 端口：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        results.extend(parse_bindings(&output.stdout, port, protocol));
    }
    Ok(results)
}

fn parse_bindings(output: &[u8], filter: Option<u16>, protocol: Protocol) -> Vec<Binding> {
    let mut pid = None;
    let mut bindings = Vec::new();
    for field in output.split(|byte| *byte == 0) {
        let field = String::from_utf8_lossy(field);
        let field = field.trim_start_matches('\n');
        if let Some(number) = field.strip_prefix('p') {
            pid = number.parse::<u32>().ok();
        } else if let (Some(pid), Some(address)) = (pid, field.strip_prefix('n')) {
            let local = address.split("->").next().unwrap_or_default();
            if let Some(port) = local
                .rsplit_once(':')
                .and_then(|(_, port)| port.parse::<u16>().ok())
                && port != 0
                && filter.is_none_or(|selected| selected == port)
            {
                bindings.push(Binding {
                    port,
                    protocol,
                    address: local.into(),
                    pid,
                });
            }
        }
    }
    bindings
}

pub(super) fn process(pid: u32) -> Result<Process> {
    let pid = i32::try_from(pid)?;
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    ensure!(bytes == size, "无法读取进程身份");
    let info = unsafe { info.assume_init() };
    let mut buffer = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    ensure!(len > 0 && (len as usize) < buffer.len(), "无法读取进程路径");
    let path = PathBuf::from(OsStr::from_bytes(
        buffer.split(|byte| *byte == 0).next().unwrap_or_default(),
    ));
    let uid = unsafe { libc::geteuid() };
    let protected = uid == 0
        || info.pbi_uid != uid
        || info.pbi_ruid != uid
        || ["/System", "/usr/libexec", "/usr/sbin", "/sbin"]
            .iter()
            .any(|root| path.starts_with(root));
    let started = u128::from(info.pbi_start_tvsec) * 1_000_000 + u128::from(info.pbi_start_tvusec);
    Ok(Process {
        path,
        started,
        protected,
    })
}

pub(super) fn end(port: u16, entry: &Entry) -> Result<()> {
    let pid = entry.binding.pid;
    ensure!(is_user_pid(pid), "该进程受保护，不能结束");
    let expected = entry.process.as_ref().context("无法确认进程身份")?;
    require_same_process(expected, &process(pid)?, pid)?;
    ensure!(
        bindings(Some(port))?.contains(&entry.binding),
        "端口占用已变化，请重新查询"
    );
    require_same_process(expected, &process(pid)?, pid)?;
    let pid = i32::try_from(pid)?;
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Err(io::Error::last_os_error()).context("系统拒绝结束进程");
    }
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline {
        if (unsafe { libc::kill(pid, 0) } != 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
            || process(pid as u32).is_ok_and(|current| current.started != expected.started)
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    bail!("已发送 SIGTERM，但进程尚未退出");
}

#[cfg(test)]
#[test]
fn lsof_parser_ignores_remote_port_matches() {
    let output =
        b"p501\0\nf4\0n127.0.0.1:3467->127.0.0.1:53\0\nf5\0n[::1]:53\0\np502\0\nf7\0n*:53\0\n";
    assert_eq!(
        parse_bindings(output, Some(53), Protocol::Udp),
        vec![
            Binding {
                port: 53,
                protocol: Protocol::Udp,
                address: "[::1]:53".into(),
                pid: 501
            },
            Binding {
                port: 53,
                protocol: Protocol::Udp,
                address: "*:53".into(),
                pid: 502
            },
        ]
    );
    let all = parse_bindings(output, None, Protocol::Udp);
    assert_eq!(
        all.iter().map(|binding| binding.port).collect::<Vec<_>>(),
        vec![3467, 53, 53]
    );
}
