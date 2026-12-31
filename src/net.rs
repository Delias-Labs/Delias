//! How Delias asks a server for something: one rule for all of its requests.

use ureq::config::ConfigBuilder;
use ureq::typestate::AgentScope;

/// The settings of a client for `url`. A proxy, from the environment or from
/// Windows' own settings, is for other machines: the daemon and a model on this
/// one are asked directly, or the proxy would be asked for itself.
pub fn asking(url: &str) -> ConfigBuilder<AgentScope> {
    let client = ureq::Agent::config_builder();
    // A company that reads its own traffic signs it with a certificate that
    // only Windows knows.
    #[cfg(windows)]
    let client = client.tls_config(
        ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    match on_this_machine(url) {
        true => client.proxy(None),
        false => client,
    }
}

fn on_this_machine(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // After a name and a password.
    let host = host.rsplit('@').next().unwrap_or_default();
    let name = match host.strip_prefix('[') {
        Some(six) => six.split(']').next(),
        None => host.split(':').next(),
    }
    .unwrap_or_default();
    let own = |ip: std::net::IpAddr| ip.is_loopback() || ip.is_unspecified();
    name.eq_ignore_ascii_case("localhost") || name.parse().is_ok_and(own)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_is_asked_without_a_proxy() {
        for (url, here) in [
            ("http://127.0.0.1:5757", true),
            ("http://localhost:11434/v1", true),
            ("http://[::1]:1234/v1", true),
            ("http://LocalHost:11434/v1", true),
            ("http://127.0.1.1:8080", true),
            ("http://0.0.0.0:11434", true),
            ("http://me:pw@localhost:11434/v1", true),
            ("http://localhost:pw@api.example.com/v1", false),
            ("http://127.example.com/v1", false),
            ("https://api.example.com/v1", false),
            ("https://localhost.example.com", false),
            ("https://api.example.com/?to=http://localhost", false),
            ("", false),
        ] {
            assert_eq!(on_this_machine(url), here, "{url}");
        }
    }
}
