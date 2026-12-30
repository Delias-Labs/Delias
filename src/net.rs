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
    crate::daemon::is_local(host)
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
            ("https://api.example.com/v1", false),
            ("https://localhost.example.com", false),
            ("https://api.example.com/?to=http://localhost", false),
            ("", false),
        ] {
            assert_eq!(on_this_machine(url), here, "{url}");
        }
    }
}
