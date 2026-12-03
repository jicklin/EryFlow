use crate::config::{self, Role, Settings};
use anyhow::{Context, Result, ensure};
use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::{BTreeMap, HashMap},
    net::Ipv4Addr,
};

const SERVICE: &str = "_eryflow._tcp.local.";

#[derive(Clone)]
pub struct Device {
    pub name: String,
    pub pin: String,
    pub role: Role,
    pub addresses: Vec<Ipv4Addr>,
    pub data_port: u16,
    pub input_port: u16,
}

impl Device {
    fn parse(info: &ServiceInfo) -> Option<Self> {
        let name = info.get_property_val_str("name")?;
        let pin = config::normalize_pin(info.get_property_val_str("pin")?)?;
        let role = match info.get_property_val_str("role")? {
            "server" => Role::Server,
            "client" => Role::Client,
            _ => return None,
        };
        let input_port = info.get_property_val_str("input")?.parse::<u16>().ok()?;
        let data_port = info.get_port();
        let mut addresses: Vec<_> = info
            .get_addresses_v4()
            .into_iter()
            .copied()
            .filter(|ip| {
                !ip.is_unspecified()
                    && !ip.is_loopback()
                    && !ip.is_multicast()
                    && !ip.is_broadcast()
            })
            .collect();
        addresses.sort_by_key(|ip| (!ip.is_private(), ip.is_link_local(), *ip));
        (config::valid_name(name)
            && input_port >= 1024
            && data_port >= 1024
            && data_port != input_port
            && !addresses.is_empty())
        .then(|| Self {
            name: name.into(),
            pin,
            role,
            addresses,
            data_port,
            input_port,
        })
    }
}

pub struct Discovery {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
    local_pin: String,
    fullname: String,
    pub devices: BTreeMap<String, Device>,
}

impl Discovery {
    pub fn start(settings: &Settings, pin: &str) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let result = (|| {
            let events = daemon.browse(SERVICE)?;
            Ok(Self {
                daemon: daemon.clone(),
                events,
                local_pin: config::normalize_pin(pin).context("本机指纹无效")?,
                fullname: String::new(),
                devices: BTreeMap::new(),
            })
        })();
        let mut discovery = match result {
            Ok(discovery) => discovery,
            Err(error) => {
                let _ = daemon.shutdown();
                return Err(error);
            }
        };
        discovery.announce(settings)?;
        Ok(discovery)
    }

    pub fn announce(&mut self, settings: &Settings) -> Result<()> {
        ensure!(
            config::valid_name(&settings.name),
            "发现服务需要有效的设备名"
        );
        let props: HashMap<String, String> = [
            ("name", settings.name.clone()),
            ("pin", self.local_pin.clone()),
            (
                "role",
                if settings.role == Role::Server {
                    "server"
                } else {
                    "client"
                }
                .into(),
            ),
            ("input", settings.input_port.to_string()),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value))
        .collect();
        let instance = format!("eryflow-{}", &self.local_pin[..24]);
        let addr = if settings.role == Role::Server && settings.bind != "0.0.0.0" {
            settings.bind.as_str()
        } else {
            ""
        };
        let info = ServiceInfo::new(
            SERVICE,
            &instance,
            &format!("{instance}.local."),
            addr,
            settings.data_port,
            props,
        )?;
        self.fullname = info.get_fullname().into();
        self.daemon.register(if addr.is_empty() {
            info.enable_addr_auto()
        } else {
            info
        })?;
        Ok(())
    }

    pub fn poll(&mut self) {
        for event in self.events.try_iter().take(64) {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let key = info.get_fullname().to_ascii_lowercase();
                    self.devices.remove(&key);
                    if let Some(device) = Device::parse(&info)
                        && device.pin != self.local_pin
                        && self.devices.len() < 100
                    {
                        self.devices.insert(key, device);
                    }
                }
                ServiceEvent::ServiceRemoved(_, name) => {
                    self.devices.remove(&name.to_ascii_lowercase());
                }
                _ => {}
            }
        }
    }

    pub fn refresh_target(&self, settings: &mut Settings) {
        if settings.role != Role::Client || !settings.follow_discovered_host {
            return;
        }
        let Some(pin) = config::normalize_pin(&settings.server_fingerprint) else {
            return;
        };
        let mut matches = self
            .devices
            .values()
            .filter(|device| device.pin == pin && device.role == Role::Server);
        if let Some(device) = matches.next()
            && matches.next().is_none()
        {
            let addr = settings
                .host
                .parse()
                .ok()
                .filter(|ip| device.addresses.contains(ip))
                .unwrap_or(device.addresses[0]);
            settings.host = addr.to_string();
            settings.input_port = device.input_port;
            settings.data_port = device.data_port;
        }
    }
}
impl Drop for Discovery {
    fn drop(&mut self) {
        if !self.fullname.is_empty() {
            let _ = self.daemon.unregister(&self.fullname);
        }
        let _ = self.daemon.shutdown();
    }
}
