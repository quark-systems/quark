//! `quarkd pair` and `quarkd devices`: sign-in for this Quark's devices, from
//! a terminal on its own machine ([`crate::pairing`]).

use std::net::SocketAddr;

use anyhow::{bail, Context};
use clap::Subcommand;
use quark_systems::{DeviceCode, ErrorBody, PairedDevice};
use reqwest::Method;

#[derive(Subcommand)]
pub enum Action {
    /// Every signed-in device, the latest used first (the default).
    List {
        /// Print them as JSON.
        #[arg(long)]
        json: bool,
    },
    /// End a device's sign-in: it must pair again to come back.
    End {
        /// The device's id or name.
        device: String,
    },
}

/// Prints a code, and a QR code when this machine knows its address.
pub async fn pair(daemon: SocketAddr, json: bool) -> anyhow::Result<()> {
    let body = call(daemon, Method::POST, "/v1/paired-devices/codes").await?;
    if json {
        println!("{}", String::from_utf8_lossy(&body));
        return Ok(());
    }
    let c: DeviceCode = serde_json::from_slice(&body)?;
    if let Some(link) = &c.link {
        let qr = qrcode::QrCode::new(link)?
            .render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Light)
            .light_color(qrcode::render::unicode::Dense1x2::Dark)
            .build();
        println!("{qr}\n");
        println!("Scan this with your phone's camera, or in Quark choose Another address:\n");
    } else {
        println!("In Quark, choose Another address and enter:\n");
    }
    println!(
        "  Address  {}",
        c.address
            .as_deref()
            .unwrap_or("where this machine is reached (--hosted-address sets it)")
    );
    println!("  Code     {}\n", c.code);
    println!("The code works once, for ten minutes.");
    Ok(())
}

pub async fn run(action: Option<Action>, daemon: SocketAddr) -> anyhow::Result<()> {
    let body = call(daemon, Method::GET, "/v1/paired-devices").await?;
    match action.unwrap_or(Action::List { json: false }) {
        Action::List { json: true } => println!("{}", String::from_utf8_lossy(&body)),
        Action::List { json: false } => {
            let list: Vec<PairedDevice> = serde_json::from_slice(&body)?;
            if list.is_empty() {
                println!("No device is signed in. `quarkd pair` lets one in.");
            }
            for d in list {
                println!("{}  {}  last seen {}", d.id, d.name, d.last_seen_at);
            }
        }
        Action::End { device } => {
            let list: Vec<PairedDevice> = serde_json::from_slice(&body)?;
            let d = find(&list, &device)?;
            call(
                daemon,
                Method::DELETE,
                &format!("/v1/paired-devices/{}", d.id),
            )
            .await?;
            println!("{} is signed out.", d.name);
        }
    }
    Ok(())
}

/// The device `key` names: by id, else by a name only one has.
fn find<'a>(list: &'a [PairedDevice], key: &str) -> anyhow::Result<&'a PairedDevice> {
    if let Some(d) = list.iter().find(|d| d.id == key) {
        return Ok(d);
    }
    let named: Vec<_> = list
        .iter()
        .filter(|d| d.name.eq_ignore_ascii_case(key))
        .collect();
    match named[..] {
        [d] => Ok(d),
        [] => bail!("no signed-in device is called {key:?}"),
        _ => bail!("{} devices are called {key:?}; give the id", named.len()),
    }
}

async fn call(daemon: SocketAddr, method: Method, path: &str) -> anyhow::Result<Vec<u8>> {
    let res = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .request(method, format!("http://{daemon}{path}"))
        .send()
        .await
        .with_context(|| format!("reaching quarkd at {daemon}; is it running?"))?;
    let ok = res.status().is_success();
    let body = res.bytes().await?.to_vec();
    if !ok {
        match serde_json::from_slice::<ErrorBody>(&body) {
            Ok(e) => bail!("{}", e.error.message),
            Err(_) => bail!("{}", String::from_utf8_lossy(&body)),
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::DeviceKind;

    #[test]
    fn a_device_is_named_by_id_or_a_name_of_its_own() {
        let d = |id: &str, name: &str| PairedDevice {
            id: id.into(),
            name: name.into(),
            kind: DeviceKind::Phone,
            paired_at: String::new(),
            last_seen_at: String::new(),
            current: false,
        };
        let list = [
            d("dev_1", "Phone"),
            d("dev_2", "Laptop"),
            d("dev_3", "laptop"),
        ];
        assert_eq!(find(&list, "phone").unwrap().id, "dev_1");
        assert_eq!(find(&list, "dev_3").unwrap().id, "dev_3");
        assert!(find(&list, "Laptop").is_err());
        assert!(find(&list, "Tablet").is_err());
    }
}
