//! The Iroh endpoint: QUIC + TLS bound to ed25519 node ids, ALPN `agentferry/1`.

use crate::{
    config::{Config, Relay},
    proto::ALPN,
};
use anyhow::{Context, Result};
use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey, Watcher,
    address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver},
    endpoint::presets,
};
use std::time::Duration;

/// Binds the endpoint as configured: relays (`AGENTFERRY_RELAY`), address lookup (`AGENTFERRY_DISCOVERY`), bind address.
pub async fn bind(cfg: &Config, key: SecretKey) -> Result<Endpoint> {
    let mut b = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(match &cfg.relay {
            Relay::N0 => iroh::endpoint::default_relay_mode(),
            Relay::Disabled => RelayMode::Disabled,
            Relay::Custom(url) => RelayMode::custom([url.clone()]),
        });
    if cfg.discovery.dns {
        b = b
            .address_lookup(PkarrPublisher::n0_dns())
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns());
    }
    if cfg.discovery.mdns {
        b = b.address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder());
    }
    if let Some(addr) = cfg.bind {
        b = b
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|e| anyhow::anyhow!("AGENTFERRY_BIND {addr}: {e}"))?;
    }
    b.bind().await.context("binding the Iroh endpoint")
}

/// This endpoint's address for a ticket: waits briefly until it knows at least one way to be reached (a direct address or
/// its home relay), then returns whatever it has.
pub async fn ticket_addr(ep: &Endpoint, wait: Duration) -> EndpointAddr {
    let mut watcher = ep.watch_addr();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let addr = watcher.get();
        let has_relay = addr.relay_urls().next().is_some();
        let has_ip = addr.ip_addrs().next().is_some();
        if has_relay || (has_ip && ep.home_relay_status().get().is_empty()) {
            return addr;
        }
        match tokio::time::timeout_at(deadline, watcher.updated()).await {
            Ok(Ok(_)) => continue,
            _ => return watcher.get(),
        }
    }
}
