//! Keep connection details out of diagnostics. Only the scheme, DNS name
//! and port should be rendered in confirmations.
use crate::{
    engine::rtmp::{self, RtmpUrl},
    i18n::tr,
};
use anyhow::{Result, ensure};

pub const MAX_SERVER: usize = 2048;
pub const MAX_KEY: usize = 4096;

impl std::fmt::Debug for RtmpUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtmpUrl")
            .field("tls", &self.tls)
            .field("host", &self.host)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl Drop for RtmpUrl {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.app.zeroize();
        self.tc_url.zeroize();
    }
}

pub fn validate(server: &str, key: &str) -> Result<RtmpUrl> {
    let invalid = tr("Servidor RTMP inválido", "Invalid RTMP server");
    ensure!(
        server.len() <= MAX_SERVER && !server.chars().any(|ch| ch.is_control() || ch.is_whitespace()),
        "{invalid}"
    );
    ensure!(
        !key.trim().is_empty() && key.len() <= MAX_KEY && !key.chars().any(char::is_control),
        "{}",
        tr("Clave de emisión inválida", "Invalid stream key")
    );
    let url = rtmp::parse_url(server)?;
    let name = url.host.strip_suffix('.').unwrap_or(&url.host);
    ensure!(
        url.port != 0
            && name.len() <= 253
            && name.split('.').all(|label| !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
        "{invalid}"
    );
    Ok(url)
}

#[test]
fn tls_client_configuration_is_ready_before_publishing() {
    let name = rustls::pki_types::ServerName::try_from("stream.example").unwrap();
    let client = rustls::ClientConnection::new(crate::tls::config(), name).unwrap();
    assert!(client.is_handshaking() && client.wants_write());
}

#[test]
fn validate_only_displays_unambiguous_hosts_and_never_logs_the_key() {
    let url = validate("rtmps://example.com/private-path", "private-key").unwrap();
    assert!(!format!("{url:?}").contains("private"));
    for server in [
        "rtmp://127.0.0.1:1935/live",
        "rtmps://a.rtmps.youtube.com:443/live2",
        "rtmps://live.twitch.tv/app",
    ] {
        assert!(validate(server, "local-test").is_ok());
    }
    for server in [
        "rtmps://user@example.com/app",
        "rtmp://one:0/app",
        "rtmp://one:bad/live",
        "rtmps://one\\two/live",
        "rtmp://one\u{202e}.example/live",
    ] {
        let e = validate(server, "local-test").err().unwrap().to_string();
        assert!(!e.contains("local-test") && !e.contains(server));
    }
}
