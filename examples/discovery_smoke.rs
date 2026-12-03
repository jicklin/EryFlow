#![allow(dead_code)]
#[path = "../src/config.rs"]
mod config;
#[path = "../src/discovery.rs"]
mod discovery;

use anyhow::{Result, ensure};
use config::{Role, Settings};
use discovery::Discovery;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

fn main() -> Result<()> {
    let host_pin = hex::encode(Sha256::digest(format!("host-{}", std::process::id())));
    let client_pin = hex::encode(Sha256::digest(format!("client-{}", std::process::id())));
    let host = Settings {
        name: "discovery-smoke-host".into(),
        ..Default::default()
    };
    let mut client = Settings {
        name: "discovery-smoke-client".into(),
        role: Role::Client,
        host: "manual-host".into(),
        ..Default::default()
    };
    let mut browser = Discovery::start(&client, &client_pin)?;
    let mut publisher = Discovery::start(&host, &host_pin)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        browser.poll();
        publisher.poll();
        if browser
            .devices
            .values()
            .any(|device| device.pin == host_pin)
            && publisher
                .devices
                .values()
                .any(|device| device.pin == client_pin)
        {
            break;
        }
        ensure!(Instant::now() < deadline, "未收到本机实例的 mDNS 广播");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        browser
            .devices
            .values()
            .all(|device| device.pin != client_pin)
    );
    client.follow_discovered_host = true;
    browser.refresh_target(&mut client);
    assert_eq!(client.host, "manual-host");
    client.server_fingerprint = host_pin;
    browser.refresh_target(&mut client);
    assert!(client.host.parse::<std::net::Ipv4Addr>().is_ok());
    println!(
        "PASS: mutual discovery, self-filtering, address update only with a saved fingerprint"
    );
    Ok(())
}
