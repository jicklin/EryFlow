use super::{Binding, Entry, Process, Protocol, is_user_pid, require_same_process};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE,
        WAIT_OBJECT_0,
    },
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP_STATE_DELETE_TCB, MIB_TCP_STATE_ESTAB,
        MIB_TCP_STATE_LISTEN, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_LH, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, SetTcpEntry, TCP_TABLE_OWNER_PID_ALL,
        UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::GetWindowsDirectoryW,
        Threading::{
            GetProcessTimes, IsProcessCritical, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
            WaitForSingleObject,
        },
    },
};

fn table<Row: Copy>(read: impl Fn(*mut std::ffi::c_void, *mut u32) -> u32) -> Result<Vec<Row>> {
    let mut size = 0;
    let first = read(ptr::null_mut(), &mut size);
    if first != ERROR_INSUFFICIENT_BUFFER {
        return Err(io::Error::from_raw_os_error(first as i32)).context("无法读取系统端口表");
    }
    for _ in 0..4 {
        let bytes = size as usize;
        ensure!(
            (4..=32 * 1024 * 1024).contains(&bytes),
            "系统端口表大小无效"
        );
        let mut buffer = vec![0_u64; bytes.div_ceil(size_of::<u64>())];
        let status = read(buffer.as_mut_ptr().cast(), &mut size);
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32)).context("无法读取系统端口表");
        }
        let count = unsafe { buffer.as_ptr().cast::<u32>().read() } as usize;
        ensure!(
            count <= (bytes - 4) / size_of::<Row>(),
            "系统端口表记录数无效"
        );
        let base = unsafe { buffer.as_ptr().cast::<u8>().add(4).cast::<Row>() };
        return Ok((0..count)
            .map(|index| unsafe { base.add(index).read_unaligned() })
            .collect());
    }
    bail!("端口表正在变化，请重试");
}

fn ipv4(address: u32, port: u32) -> SocketAddr {
    SocketAddrV4::new(
        Ipv4Addr::from(address.to_ne_bytes()),
        u16::from_be(port as u16),
    )
    .into()
}

fn ipv6(address: [u8; 16], port: u32, scope_id: u32) -> SocketAddr {
    SocketAddrV6::new(
        Ipv6Addr::from(address),
        u16::from_be(port as u16),
        0,
        u32::from_be(scope_id),
    )
    .into()
}

pub(super) fn bindings(port: Option<u16>) -> Result<Vec<Binding>> {
    let tcp = |family: u16| {
        move |buffer, size| unsafe {
            GetExtendedTcpTable(buffer, size, 0, family.into(), TCP_TABLE_OWNER_PID_ALL, 0)
        }
    };
    let udp = |family: u16| {
        move |buffer, size| unsafe {
            GetExtendedUdpTable(buffer, size, 0, family.into(), UDP_TABLE_OWNER_PID, 0)
        }
    };
    let mut results = Vec::new();
    let mut add = |local: SocketAddr, pid, tcp_state: Option<u32>, remote: Option<SocketAddr>| {
        let bound_port = local.port();
        if bound_port != 0 && port.is_none_or(|port| port == bound_port) {
            results.push(Binding {
                port: bound_port,
                protocol: if tcp_state.is_some() {
                    Protocol::Tcp
                } else {
                    Protocol::Udp
                },
                address: local.to_string(),
                pid,
                tcp_state,
                remote: remote.filter(|remote| {
                    tcp_state != Some(MIB_TCP_STATE_LISTEN as u32) && remote.port() != 0
                }),
            });
        }
    };
    for row in table::<MIB_TCPROW_OWNER_PID>(tcp(AF_INET))? {
        add(
            ipv4(row.dwLocalAddr, row.dwLocalPort),
            row.dwOwningPid,
            Some(row.dwState),
            Some(ipv4(row.dwRemoteAddr, row.dwRemotePort)),
        );
    }
    for row in table::<MIB_TCP6ROW_OWNER_PID>(tcp(AF_INET6))? {
        add(
            ipv6(row.ucLocalAddr, row.dwLocalPort, row.dwLocalScopeId),
            row.dwOwningPid,
            Some(row.dwState),
            Some(ipv6(
                row.ucRemoteAddr,
                row.dwRemotePort,
                row.dwRemoteScopeId,
            )),
        );
    }
    for row in table::<MIB_UDPROW_OWNER_PID>(udp(AF_INET))? {
        add(
            ipv4(row.dwLocalAddr, row.dwLocalPort),
            row.dwOwningPid,
            None,
            None,
        );
    }
    for row in table::<MIB_UDP6ROW_OWNER_PID>(udp(AF_INET6))? {
        add(
            ipv6(row.ucLocalAddr, row.dwLocalPort, row.dwLocalScopeId),
            row.dwOwningPid,
            None,
            None,
        );
    }
    Ok(results)
}

fn disconnect_endpoints(binding: &Binding) -> Option<(SocketAddrV4, SocketAddrV4)> {
    if binding.tcp_state != Some(MIB_TCP_STATE_ESTAB as u32) {
        return None;
    }
    match (binding.address.parse::<SocketAddr>().ok()?, binding.remote?) {
        (SocketAddr::V4(local), SocketAddr::V4(remote)) => Some((local, remote)),
        _ => None,
    }
}

pub(super) fn can_disconnect(binding: &Binding) -> bool {
    disconnect_endpoints(binding).is_some()
}

pub(super) fn disconnect(entry: &Entry) -> Result<()> {
    let binding = &entry.binding;
    let (local, remote) = disconnect_endpoints(binding).context("只支持断开已连接的 IPv4 TCP")?;
    let expected = entry.process.as_ref().context("无法确认进程身份")?;
    let pid = binding.pid;
    let handle = Handle::open(pid, 0)?;
    require_same_process(expected, &handle.info(pid)?, pid)?;
    ensure!(
        bindings(Some(binding.port))?.contains(binding),
        "连接已变化，请刷新列表"
    );
    require_same_process(expected, &handle.info(pid)?, pid)?;

    // SetTcpEntry identifies an IPv4 connection by its local and remote endpoints.
    let row = MIB_TCPROW_LH {
        Anonymous: windows_sys::Win32::NetworkManagement::IpHelper::MIB_TCPROW_LH_0 {
            dwState: MIB_TCP_STATE_DELETE_TCB as u32,
        },
        dwLocalAddr: u32::from_ne_bytes(local.ip().octets()),
        dwLocalPort: u32::from(local.port().to_be()),
        dwRemoteAddr: u32::from_ne_bytes(remote.ip().octets()),
        dwRemotePort: u32::from(remote.port().to_be()),
    };
    let status = unsafe { SetTcpEntry(&row) };
    match status {
        0 => Ok(()),
        ERROR_ACCESS_DENIED => bail!("Windows 要求管理员权限才能断开连接"),
        _ => Err(io::Error::from_raw_os_error(status as i32)).context("系统拒绝断开连接"),
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Handle {
    fn open(pid: u32, access: u32) -> Result<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | access, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error()).context("无法打开进程（可能已退出或权限不足）");
        }
        Ok(Self(handle))
    }

    fn info(&self, pid: u32) -> Result<Process> {
        let mut name = vec![0_u16; 32_768];
        let mut len = name.len() as u32;
        if unsafe { QueryFullProcessImageNameW(self.0, 0, name.as_mut_ptr(), &mut len) } == 0 {
            return Err(io::Error::last_os_error()).context("无法读取进程路径");
        }
        let path = PathBuf::from(OsString::from_wide(&name[..len as usize]));
        let (mut started, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if unsafe { GetProcessTimes(self.0, &mut started, &mut exit, &mut kernel, &mut user) } == 0
        {
            return Err(io::Error::last_os_error()).context("无法读取进程启动时间");
        }
        let mut critical = 1;
        let mut session = 0;
        let mut current_session = 0;
        let protected = unsafe { IsProcessCritical(self.0, &mut critical) } == 0
            || critical != 0
            || unsafe { ProcessIdToSessionId(pid, &mut session) } == 0
            || unsafe { ProcessIdToSessionId(std::process::id(), &mut current_session) } == 0
            || session == 0
            || session != current_session
            || is_windows_path(&path);
        let started =
            (u128::from(started.dwHighDateTime) << 32) | u128::from(started.dwLowDateTime);
        Ok(Process {
            path,
            started,
            protected,
        })
    }
}

fn is_windows_path(path: &std::path::Path) -> bool {
    let mut buffer = [0_u16; 260];
    let len = unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return true;
    }
    let windows = String::from_utf16_lossy(&buffer[..len]).to_ascii_lowercase();
    let path = path.to_string_lossy().to_ascii_lowercase();
    path.strip_prefix(&windows)
        .is_some_and(|rest| rest.starts_with('\\'))
}

pub(super) fn process(pid: u32) -> Result<Process> {
    Handle::open(pid, 0)?.info(pid)
}

pub(super) fn end(port: u16, entry: &Entry) -> Result<()> {
    let pid = entry.binding.pid;
    ensure!(is_user_pid(pid), "该进程受保护，不能结束");
    let expected = entry.process.as_ref().context("无法确认进程身份")?;
    let handle = Handle::open(pid, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE)?;
    require_same_process(expected, &handle.info(pid)?, pid)?;
    ensure!(
        bindings(Some(port))?.contains(&entry.binding),
        "端口占用已变化，请重新查询"
    );
    require_same_process(expected, &handle.info(pid)?, pid)?;
    if unsafe { TerminateProcess(handle.0, 1) } == 0 {
        return Err(io::Error::last_os_error()).context("系统拒绝结束进程");
    }
    ensure!(
        unsafe { WaitForSingleObject(handle.0, 1500) } == WAIT_OBJECT_0,
        "已发出结束请求，但尚未确认进程退出"
    );
    Ok(())
}

#[cfg(test)]
mod end_tests {
    use super::*;
    use std::{
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const ADDRESS_FILE: &str = "ERYFLOW_PORT_LOOKUP_TEST_ADDRESS_FILE";

    #[test]
    #[ignore = "test helper, runs only as a subprocess"]
    fn disposable_listener() -> Result<()> {
        let address_file = std::env::var_os(ADDRESS_FILE).context("missing test address file")?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std::fs::write(address_file, listener.local_addr()?.to_string())?;
        thread::sleep(Duration::from_secs(20));
        drop(listener);
        Ok(())
    }

    struct TestChild(Child);

    impl Drop for TestChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn ends_only_the_confirmed_listener() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let address_file = directory.path().join("address");
        let mut child = TestChild(
            Command::new(std::env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    "port_lookup::platform::end_tests::disposable_listener",
                ])
                .env(ADDRESS_FILE, &address_file)
                .stdout(Stdio::null())
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let address: std::net::SocketAddr = loop {
            if let Ok(address_text) = std::fs::read_to_string(&address_file)
                && let Ok(address) = address_text.parse()
            {
                break address;
            }
            ensure!(
                Instant::now() < deadline && child.0.try_wait()?.is_none(),
                "测试子进程未就绪"
            );
            thread::sleep(Duration::from_millis(20));
        };
        let port = address.port();
        let entry = super::super::lookup(None)?
            .into_iter()
            .find(|entry| entry.binding.pid == child.0.id() && entry.binding.port == port)
            .context("未找到测试监听进程")?;
        let mut stale = entry.clone();
        stale
            .process
            .as_mut()
            .context("未找到测试进程身份")?
            .started += 1;
        assert!(end(port, &stale).is_err());
        assert!(child.0.try_wait()?.is_none());
        let wrong_port = if port == 65535 { port - 1 } else { port + 1 };
        assert!(end(wrong_port, &entry).is_err());
        assert!(child.0.try_wait()?.is_none());
        if entry
            .process
            .as_ref()
            .is_some_and(|process| process.can_end(child.0.id()))
        {
            end(port, &entry)?;
            assert!(!child.0.wait()?.success());
            assert!(!bindings(None)?.contains(&entry.binding));
        } else {
            assert!(end(port, &entry).is_err());
            assert!(child.0.try_wait()?.is_none());
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn finds_tcp_and_udp_bound_by_this_process() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let socket = std::net::UdpSocket::bind("127.0.0.1:0")?;
    let all = super::lookup(None)?;
    assert!(
        all.windows(2)
            .all(|pair| pair[0].binding.port <= pair[1].binding.port)
    );
    for (address, protocol) in [
        (listener.local_addr()?, Protocol::Tcp),
        (socket.local_addr()?, Protocol::Udp),
    ] {
        let expected = Binding {
            port: address.port(),
            protocol,
            address: address.to_string(),
            pid: std::process::id(),
            tcp_state: (protocol == Protocol::Tcp).then_some(MIB_TCP_STATE_LISTEN as u32),
            remote: None,
        };
        let filtered = bindings(Some(address.port()))?;
        assert!(
            filtered
                .iter()
                .all(|binding| binding.port == address.port())
        );
        assert!(filtered.contains(&expected));
        assert!(all.iter().any(|entry| entry.binding == expected));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn reads_both_ends_of_an_established_loopback_connection() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let server_address = listener.local_addr()?;
    let client = std::net::TcpStream::connect(server_address)?;
    let client_address = client.local_addr()?;
    let (_accepted, peer) = listener.accept()?;
    assert_eq!(peer, client_address);

    let rows = bindings(None)?;
    for (local, remote) in [
        (client_address, server_address),
        (server_address, client_address),
    ] {
        let binding = rows
            .iter()
            .find(|row| {
                row.pid == std::process::id()
                    && row.address == local.to_string()
                    && row.remote == Some(remote)
            })
            .context("未找到回环连接端点")?;
        assert_eq!(binding.tcp_state, Some(MIB_TCP_STATE_ESTAB as u32));
        assert!(can_disconnect(binding));
    }
    let listener = rows
        .iter()
        .find(|row| {
            row.pid == std::process::id()
                && row.address == server_address.to_string()
                && row.tcp_state == Some(MIB_TCP_STATE_LISTEN as u32)
        })
        .context("未找到回环监听")?;
    assert_eq!(listener.remote, None);
    assert!(!can_disconnect(listener));
    Ok(())
}
