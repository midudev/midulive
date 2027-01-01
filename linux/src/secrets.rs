//! Servers and stream keys in the system keyring, one item per destination.
//! Keeping both together means a changed server never receives a saved key.
use crate::endpoint;
use anyhow::{Context, Result};
use gst::glib;
use zeroize::Zeroizing;

pub type Secret = (Zeroizing<String>, Zeroizing<String>);

fn attributes(id: &str) -> [(&str, &str); 2] {
    [("application", "dev.midu.Midulive"), ("destination", id)]
}

fn decode(secret: &[u8]) -> Result<Secret> {
    let text = std::str::from_utf8(secret).context("Invalid saved destination")?;
    let (server, key) = text.split_once('\0').context("Invalid saved destination")?;
    endpoint::validate(server, key)?;
    Ok((Zeroizing::new(server.to_owned()), Zeroizing::new(key.to_owned())))
}

/// Blocks while the keyring asks to be unlocked. Never call it from GTK.
pub fn load(ids: &[u64]) -> Result<Vec<(u64, Secret)>> {
    glib::MainContext::new().block_on(async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        let mut found = Vec::new();
        for id in ids {
            let name = id.to_string();
            for item in keyring.search_items(&attributes(&name)).await? {
                if let Ok(secret) = decode(item.secret().await?.as_bytes()) {
                    found.push((*id, secret));
                    break;
                }
            }
        }
        Ok(found)
    })
}

pub fn save(id: u64, platform: &str, server: &str, key: &str) -> Result<()> {
    endpoint::validate(server, key)?;
    let secret = Zeroizing::new(format!("{server}\0{key}"));
    glib::MainContext::new().block_on(async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        let (label, name) = (format!("Midulive · {platform}"), id.to_string());
        keyring
            .create_item(&label, &attributes(&name), secret.as_bytes(), true)
            .await?;
        Ok(())
    })
}

pub fn forget(id: u64) -> Result<()> {
    glib::MainContext::new().block_on(async {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        keyring.delete(&attributes(&id.to_string())).await?;
        Ok(())
    })
}

#[test]
fn saved_destinations_are_checked_before_use() {
    assert!(decode(b"rtmps://live.example.com/app\0key").is_ok());
    for bad in [
        &b"rtmps://live.example.com/app"[..],
        b"http://example.com\0key",
        b"rtmps://live.example.com/app\0",
        b"\xff\0key",
    ] {
        assert!(decode(bad).is_err());
    }
}

/// Needs a throwaway session bus with a keyring, as in `check-devices.sh`.
#[test]
#[ignore = "Only with a disposable keyring"]
fn a_disposable_keyring_stores_replaces_and_forgets() -> Result<()> {
    anyhow::ensure!(
        std::env::var("MIDULIVE_TEST_DEVICES").as_deref() == Ok("1"),
        "Use an isolated keyring"
    );
    save(7, "Test", "rtmps://one.example.com/app", "first")?;
    save(7, "Test", "rtmps://two.example.com/app", "second")?;
    let found = load(&[7, 8])?;
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].1.0.as_str(), found[0].1.1.as_str()),
        ("rtmps://two.example.com/app", "second")
    );
    forget(7)?;
    assert!(load(&[7])?.is_empty());
    Ok(())
}
