//! The connection ticket: the listener's public key plus the addresses where it
//! can be reached, as one line of text that can be copied to the other computer.
//!
//! Format: `evlink1:<endpoint id, 64 hex chars>@<addr>,<addr>,...`
//! where each `<addr>` is `ip:<socket address>` or `relay:<url>`, for example
//! `evlink1:9f2c...e1@ip:192.168.1.20:51515,ip:[fd00::5]:51515`.
//!
//! The key is the identity: Iroh's TLS handshake proves the far end holds the
//! private half of exactly this key, so a wrong or spoofed address cannot
//! impersonate the listener.

use std::{net::SocketAddr, str::FromStr};

use anyhow::{Context, bail};
use iroh::{EndpointAddr, EndpointId, RelayUrl, TransportAddr};

const PREFIX: &str = "evlink1:";

/// Turns an endpoint address into a ticket string.
pub fn encode(addr: &EndpointAddr) -> String {
    let parts: Vec<String> = addr
        .addrs
        .iter()
        .filter_map(|a| match a {
            TransportAddr::Ip(sa) => Some(format!("ip:{sa}")),
            TransportAddr::Relay(url) => Some(format!("relay:{url}")),
            _ => None,
        })
        .collect();
    format!("{PREFIX}{}@{}", addr.id, parts.join(","))
}

/// Reads a ticket string back into an endpoint address.
pub fn decode(ticket: &str) -> anyhow::Result<EndpointAddr> {
    let ticket = ticket.trim();
    let Some(rest) = ticket.strip_prefix(PREFIX) else {
        bail!("this is not an Evani.Link ticket (it should start with \"{PREFIX}\")");
    };
    let (id, addrs) = match rest.split_once('@') {
        Some((id, addrs)) => (id, addrs),
        None => (rest, ""),
    };
    let id = EndpointId::from_str(id).context("the key in the ticket is not valid")?;
    let mut out = EndpointAddr::new(id);
    for part in addrs.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(sa) = part.strip_prefix("ip:") {
            let sa = SocketAddr::from_str(sa)
                .with_context(|| format!("bad address in the ticket: {part}"))?;
            out = out.with_ip_addr(sa);
        } else if let Some(url) = part.strip_prefix("relay:") {
            let url = RelayUrl::from_str(url)
                .with_context(|| format!("bad relay address in the ticket: {part}"))?;
            out = out.with_relay_url(url);
        } else {
            bail!("unknown address kind in the ticket: {part}");
        }
    }
    if out.is_empty() {
        bail!("the ticket has a key but no address to reach it at");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn key() -> EndpointId {
        SecretKey::from_bytes(&[7u8; 32]).public()
    }

    #[test]
    fn round_trip_ipv4_ipv6_and_relay() {
        let addr = EndpointAddr::new(key())
            .with_ip_addr("192.168.1.20:51515".parse().unwrap())
            .with_ip_addr("[fd00::5]:51515".parse().unwrap())
            .with_relay_url("https://relay.example.org./".parse().unwrap());
        let t = encode(&addr);
        assert!(t.starts_with("evlink1:"));
        assert_eq!(decode(&t).unwrap(), addr);
    }

    #[test]
    fn rejects_other_text() {
        assert!(decode("hello").is_err());
        assert!(decode(&format!("evlink1:{}", key())).is_err(), "no address");
        assert!(decode("evlink1:nothex@ip:127.0.0.1:1").is_err());
        assert!(decode(&format!("evlink1:{}@tcp:1.2.3.4:5", key())).is_err());
    }

    #[test]
    fn tolerates_surrounding_whitespace() {
        let addr = EndpointAddr::new(key()).with_ip_addr("127.0.0.1:4000".parse().unwrap());
        let t = format!("  {}\r\n", encode(&addr));
        assert_eq!(decode(&t).unwrap(), addr);
    }
}
