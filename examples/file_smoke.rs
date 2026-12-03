#![allow(dead_code)]
#[path = "../src/audio.rs"]
mod audio;
#[path = "../src/config.rs"]
mod config;
#[path = "../src/file_clip.rs"]
mod file_clip;
#[path = "../src/identity.rs"]
mod identity;
#[path = "../src/network.rs"]
mod network;
#[path = "../src/transfer.rs"]
mod transfer;
#[path = "../src/wire.rs"]
mod wire;
use config::{Peer, Role, Settings};
use network::{Media, Network};
use std::{
    fs,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};
use transfer::Command;
fn wait(check: impl Fn() -> bool) -> anyhow::Result<()> {
    let until = Instant::now() + Duration::from_secs(15);
    while !check() {
        anyhow::ensure!(Instant::now() < until, "timed out");
        sleep(Duration::from_millis(20));
    }
    Ok(())
}
fn main() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let host = identity::Identity::load(&root.join("host"))?;
    let a = identity::Identity::load(&root.join("a"))?;
    let b = identity::Identity::load(&root.join("b"))?;
    let server = std::net::TcpListener::bind("127.0.0.1:0")?;
    let data_port = server.local_addr()?.port();
    drop(server);
    let hostnet = Network::start(
        Settings {
            bind: "127.0.0.1".into(),
            name: "host".into(),
            data_port,
            peers: vec![
                Peer {
                    name: "alpha".into(),
                    fingerprint: a.pin.clone(),
                    ..Default::default()
                },
                Peer {
                    name: "beta".into(),
                    fingerprint: b.pin.clone(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        &host,
        Arc::new(Media::default()),
    )?;
    let connect = |name: &str, id: &identity::Identity| {
        Network::start(
            Settings {
                role: Role::Client,
                name: name.into(),
                host: "127.0.0.1".into(),
                server_fingerprint: host.pin.clone(),
                data_port,
                ..Default::default()
            },
            id,
            Arc::new(Media::default()),
        )
    };
    let alpha = connect("alpha", &a)?;
    let beta = connect("beta", &b)?;
    wait(|| alpha.file_targets().contains(&"beta".into()))?;
    let src = root.join("movie.mp4");
    let dir = root.join("received");
    fs::create_dir(&dir)?;
    let settings_file = root.join("receiver-settings.json");
    config::save(
        &settings_file,
        &Settings {
            receive_folder: dir.display().to_string(),
            ..Default::default()
        },
    )?;
    let receiver_settings: Settings = config::load(&settings_file)?;
    let bytes = vec![0x82; 9 * 1024 * 1024 + 53];
    fs::write(&src, &bytes)?;
    for action in ["accept", "collision", "reject"] {
        alpha
            .files
            .submit(Command::Send("beta".into(), src.clone()))?;
        wait(|| beta.files.view().pending)?;
        let view = beta.files.view();
        assert_eq!(view.peer, "alpha");
        assert!(!hostnet.files.view().active);
        if action == "accept" {
            assert_eq!(fs::read_dir(&dir)?.count(), 0);
        }
        let cmd = if action == "reject" {
            Command::Cancel(view.peer, view.id)
        } else {
            Command::Accept(
                view.peer,
                view.id,
                receiver_settings.default_receive_folder().into(),
            )
        };
        beta.files.submit(cmd)?;
        wait(|| !alpha.files.view().active && !beta.files.view().active)?;
        if action == "accept" {
            assert!(alpha.files.view().status.contains("已保存"));
            fs::write(dir.join("movie.mp4"), {
                assert_eq!(fs::read(dir.join("movie.mp4"))?, bytes);
                b"original"
            })?;
        } else {
            assert_eq!(fs::read(dir.join("movie.mp4"))?, b"original");
        }
    }
    println!("PASS: relay, consent, >8 MiB transfer, no overwrite, refusal");
    Ok(())
}
