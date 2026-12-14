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
#[path = "../src/remote_session.rs"]
mod remote_session;
#[path = "../src/transfer.rs"]
mod transfer;
#[path = "../src/wire.rs"]
mod wire;
use config::{Peer, Role, Settings};
use network::{ClientLatency, Media, Network};
use remote_session::RemotePhase;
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
    let mut host_settings = Settings {
        input_sharing: false,
        desktop_pet: true,
        pet_movers: true,
        pet_cinema: true,
        bind: "127.0.0.1".into(),
        name: "host".into(),
        data_port,
        peers: vec![Peer {
            name: "alpha".into(),
            fingerprint: a.pin.clone(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let hostnet = Network::start(host_settings.clone(), &host, Arc::new(Media::default()), 0)?;
    let connect = |name: &str, id: &identity::Identity, lounge_stock| {
        Network::start(
            Settings {
                input_sharing: false,
                desktop_pet: name == "alpha",
                pet_movers: name == "alpha",
                pet_lounge: name == "alpha",
                pet_cinema: name == "alpha",
                role: Role::Client,
                name: name.into(),
                host: "127.0.0.1".into(),
                server_fingerprint: host.pin.clone(),
                data_port,
                ..Default::default()
            },
            id,
            Arc::new(Media::default()),
            lounge_stock,
        )
    };
    let alpha = connect("alpha", &a, wire::Furniture::Sofa.bit())?;
    let applicant = Settings {
        role: Role::Client,
        name: "beta".into(),
        host: "127.0.0.1".into(),
        server_fingerprint: host.pin.clone(),
        data_port,
        ..Default::default()
    };
    for accept in [false, true] {
        let result = network::request_pair(&applicant, &b)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let network::Event::PairRequest(request) = hostnet
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))?
            {
                assert_eq!(request.pin, b.pin);
                assert_eq!(request.name, "beta");
                assert!(!hostnet.file_targets().contains(&request.name));
                if accept {
                    host_settings.peers.push(Peer {
                        name: request.name,
                        fingerprint: request.pin,
                        x: 1,
                        y: 0,
                    });
                    hostnet.update_trusted(&host_settings, &host)?;
                }
                assert!(request.reply.send(accept).is_ok());
                break;
            }
        }
        assert_eq!(result.recv_timeout(Duration::from_secs(5))?.is_ok(), accept);
    }
    let beta = connect("beta", &b, 0)?;
    wait(|| alpha.file_targets().contains(&"beta".into()))?;
    if cfg!(any(windows, target_os = "macos")) {
        assert!(alpha.request_remote("beta").is_err());
        for (viewer, sharer, name) in [(&alpha, &hostnet, "host"), (&hostnet, &alpha, "alpha")] {
            viewer.request_remote(name)?;
            wait(|| {
                sharer
                    .remote_status()
                    .is_some_and(|status| status.phase == RemotePhase::Incoming)
            })?;
            let status = sharer.remote_status().unwrap();
            assert!(status.clear && status.updates);
            let (mut settings, viewer_pin) = if name == "host" {
                (host_settings.clone(), &a.pin)
            } else {
                (
                    Settings {
                        name: "alpha".into(),
                        ..applicant.clone()
                    },
                    &host.pin,
                )
            };
            assert!(!sharer.auto_accepts(&settings, &status));
            settings
                .remote_auto_accept
                .insert(b.pin.clone(), status.peer.clone());
            assert!(!sharer.auto_accepts(&settings, &status));
            settings
                .remote_auto_accept
                .insert(viewer_pin.clone(), status.peer.clone());
            let saved = root.join("remote-settings.json");
            config::save(&saved, &settings)?;
            let mut saved_settings = config::load_settings(&saved)?;
            assert!(sharer.auto_accepts(&saved_settings, &status));
            let mut stale = status.clone();
            stale.token.link += 1;
            assert!(!sharer.auto_accepts(&saved_settings, &stale));
            saved_settings.remote_auto_accept.remove(viewer_pin);
            assert!(!sharer.auto_accepts(&saved_settings, &status));
            settings.peers.clear();
            settings.server_fingerprint.clear();
            settings.prune_remote_access();
            assert!(settings.remote_auto_accept.is_empty());
            let share = status.token;
            let view = viewer.remote_status().unwrap().token;
            assert!(sharer.remote_capture().lock().unwrap().capture().is_none());
            assert!(
                viewer
                    .remote_input(view, vec![wire::RemoteInput::Release])
                    .is_err()
            );
            sharer.respond_remote(share, true)?;
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                .encode_image(&image::RgbImage::new(8, 8))?;
            let sharing = sharer.remote_capture();
            let viewing = viewer.remote_capture();
            sharing
                .lock()
                .unwrap()
                .send_clear_frame(share, Arc::new(wire::ClearFrame { jpeg }));
            sharing.lock().unwrap().send_cursor(share, Some([123, 456]));
            let decoded = std::cell::Cell::new(None);
            wait(|| {
                if let Some(frame) = viewing.lock().unwrap().frame(view) {
                    let image = image::load_from_memory_with_format(
                        frame.as_ref(),
                        image::ImageFormat::Jpeg,
                    )
                    .unwrap();
                    assert_eq!((image.width(), image.height()), (8, 8));
                    decoded.set(frame.sequence);
                }
                decoded.get().is_some()
            })?;
            assert!(!sharing.lock().unwrap().ready_for_frame(share));
            sharing.lock().unwrap().send_clear_frame(
                share,
                Arc::new(wire::ClearFrame {
                    jpeg: vec![0xff, 0xd8],
                }),
            );
            wait(|| {
                viewer
                    .remote_status()
                    .is_some_and(|status| status.cursor == Some([123, 456]))
            })?;
            assert!(viewing.lock().unwrap().frame(view).is_none());
            viewing
                .lock()
                .unwrap()
                .set_resolution(view, wire::RemoteResolution::Sharp)?;
            viewing.lock().unwrap().frame_displayed(view, decoded.get());
            wait(|| {
                sharing.lock().unwrap().capture_resolution(share)
                    == Some(wire::RemoteResolution::Sharp)
            })?;
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbImage::new(2, 2).write_to(&mut png, image::ImageFormat::Png)?;
            sharing
                .lock()
                .unwrap()
                .send_region(share, [3, 4], png.into_inner());
            wait(|| {
                let mut desk = viewing.lock().unwrap();
                let Some(frame) = desk.frame(view) else {
                    return false;
                };
                assert!(matches!(
                    frame.image,
                    remote_session::FrameData::Region([3, 4], _)
                ));
                assert_eq!(image::load_from_memory(frame.as_ref()).unwrap().width(), 2);
                desk.frame_displayed(view, frame.sequence);
                true
            })?;
            wait(|| sharing.lock().unwrap().ready_for_frame(share))?;
            sharing.lock().unwrap().send_unchanged(share);
            wait(|| sharing.lock().unwrap().ready_for_frame(share))?;
            assert!(viewing.lock().unwrap().frame(view).is_none());
            sharing.lock().unwrap().send_cursor(share, None);
            wait(|| {
                viewer
                    .remote_status()
                    .is_some_and(|status| status.cursor.is_none())
            })?;
            viewer.remote_input(view, vec![wire::RemoteInput::Release])?;
            let received = std::cell::Cell::new(false);
            wait(|| {
                sharer
                    .remote_capture()
                    .lock()
                    .unwrap()
                    .apply_input(share, |input| {
                        assert!(matches!(input, wire::RemoteInput::Release));
                        received.set(true);
                        Ok(())
                    });
                received.get()
            })?;
            viewer.end_remote(view);
            wait(|| sharer.remote_status().is_none())?;
            assert!(viewer.remote_input(view, vec![]).is_err());
        }
        beta.request_remote("host")?;
        wait(|| hostnet.remote_status().is_some())?;
        let share = hostnet.remote_status().unwrap().token;
        hostnet
            .remote_capture()
            .lock()
            .unwrap()
            .allow_view_only(share)?;
        wait(|| beta.remote_status().is_some_and(|status| status.view_only))?;
        beta.end_remote(beta.remote_status().unwrap().token);
        wait(|| hostnet.remote_status().is_none())?;
        println!(
            "PASS: bidirectional remote desktop approval, certificate-bound auto-accept and revocation, view-only, partial frames, idle refresh, pacing, resolution, cursor, input and termination"
        );
    }
    wait(|| matches!(alpha.pet_route(), Some((0, 2, _))))?;
    assert!(matches!(hostnet.pet_route(), Some((1, 2, _))));
    assert!(beta.pet_route().is_none());
    for name in ["alpha", "beta"] {
        wait(|| {
            hostnet
                .client_connection(name)
                .is_some_and(|connection| matches!(connection.latency, ClientLatency::Measured(_)))
        })?;
        let connection = hostnet.client_connection(name).unwrap();
        assert!(connection.address.ip().is_loopback());
        assert!(!connection.uptime.is_zero());
    }
    assert!(alpha.client_connection("host").is_none());
    println!("PASS: data latency, connection IP and uptime for both clients");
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
        let sent = alpha.files.records.recv_timeout(Duration::from_secs(1))?;
        let received = beta.files.records.recv_timeout(Duration::from_secs(1))?;
        assert!(!sent.received && received.received);
        assert_eq!(sent.name, "movie.mp4");
        assert_eq!(received.bytes, bytes.len() as u64);
        assert_eq!(sent.peer, "beta");
        assert_eq!(received.peer, "alpha");
        assert_eq!(
            received.outcome,
            match action {
                "accept" => transfer::Outcome::Saved,
                "collision" => transfer::Outcome::Failed,
                _ => transfer::Outcome::Stopped,
            }
        );
        assert_eq!(
            sent.outcome,
            if action == "accept" {
                transfer::Outcome::Saved
            } else {
                transfer::Outcome::Stopped
            }
        );
        let journal = root.join("transfer-history.json");
        config::save(&journal, &vec![received])?;
        let restored: Vec<transfer::Record> = config::load(&journal)?;
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].name, sent.name);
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
    #[cfg(any(windows, target_os = "macos"))]
    {
        use wire::Furniture;
        wait(|| hostnet.pet_movers_ready())?;
        assert!(hostnet.pet_cinema_ready());
        assert_eq!(
            hostnet.send_pet_move(Furniture::Sofa),
            Some((Furniture::Chair, false))
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let network::Event::PetMove(furniture, left, _) = alpha
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))?
            {
                assert_eq!((furniture, left), (Furniture::Chair, false));
                break;
            }
        }
        alpha.set_lounge_stock(Furniture::STOCK_MASK);
        wait(|| !hostnet.pet_movers_ready())?;
        assert_eq!(hostnet.send_pet_move(Furniture::Sofa), None);
        assert_eq!(hostnet.send_pet_cinema(), Some(false));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(
                alpha
                    .events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))?,
                network::Event::PetCinema(_)
            ) {
                break;
            }
        }
        hostnet.request_remote("beta")?;
        wait(|| beta.remote_status().is_some())?;
        let pending_remote = hostnet.remote_status().unwrap().token;
        drop(beta);
        wait(|| !hostnet.file_targets().iter().any(|name| name == "beta"))?;
        assert!(hostnet.remote_status().is_none());
        assert!(hostnet.remote_input(pending_remote, vec![]).is_err());
        drop(alpha);
        wait(|| !hostnet.file_targets().iter().any(|name| name == "alpha"))?;
        assert!(hostnet.client_connection("alpha").is_none());
        assert!(!hostnet.pet_cinema_ready());
        assert_eq!(hostnet.send_pet_cinema(), None);
        let empty = connect("alpha", &a, 0)?;
        wait(|| hostnet.pet_movers_ready())?;
        assert!(!hostnet.pet_cinema_ready());
        empty.set_lounge_stock(Furniture::Sofa.bit());
        wait(|| hostnet.pet_cinema_ready())?;
        drop(empty);
        wait(|| !hostnet.file_targets().iter().any(|name| name == "alpha"))?;
        let _restored = connect("alpha", &a, Furniture::Sofa.bit() | Furniture::Chair.bit())?;
        wait(|| hostnet.pet_movers_ready())?;
        assert_eq!(
            hostnet.send_pet_move(Furniture::Sofa),
            Some((Furniture::Lamp, false))
        );
        println!("PASS: lounge inventory update, no duplicate delivery, reconnect");
        println!("PASS: cinema needs a ready sofa, reaches paired client, stops on disconnect");
    }
    Ok(())
}
