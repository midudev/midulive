//! Raíces de confianza y configuración compartidas por RTMPS y HTTPS.

use std::sync::{Arc, OnceLock};

pub(crate) fn config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[cfg(not(any(windows, target_os = "linux")))]
            let builder = rustls::ClientConfig::builder();
            #[cfg(any(windows, target_os = "linux"))]
            let builder = rustls::ClientConfig::builder_with_provider(
                rustls::crypto::aws_lc_rs::default_provider().into(),
            ).with_safe_default_protocol_versions().expect("TLS 1.2/1.3 with AWS-LC");
            Arc::new(builder.with_root_certificates(roots).with_no_client_auth())
        })
        .clone()
}
