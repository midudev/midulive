//! Read-only Twitch chat. Anybody can read a public channel without an account,
//! under one of the guest names that Twitch reserves for this.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/twitch/chat.rs"]
pub mod chat;

/// What the shared chat connection expects from an account.
pub mod api {
    use anyhow::{Result, bail};

    pub struct Client {
        nick: String,
    }

    impl Client {
        pub fn guest() -> Self {
            let clock = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |t| t.subsec_micros());
            Self {
                nick: format!("justinfan{}", 10_000 + clock % 80_000),
            }
        }

        pub fn nick<'a>(&'a self, _channel: &'a str) -> &'a str {
            &self.nick
        }

        pub fn access_token(&self) -> (String, u64) {
            ("guest".into(), 0)
        }

        pub fn refresh(&self, _generation: u64) -> Result<()> {
            bail!("Twitch rejected the guest session")
        }
    }

    pub fn needs_login(_error: &anyhow::Error) -> bool {
        false
    }
}

/// The channel in a name or an address that somebody pasted.
pub fn channel(text: &str) -> Option<String> {
    let text = text.trim();
    let path = text
        .split_once("twitch.tv/")
        .map_or(text, |(_, path)| path.strip_prefix("popout/").unwrap_or(path));
    let name = path.split(['/', '?', '#']).next()?.trim_start_matches('@');
    let valid =
        (1..=25).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then(|| name.to_ascii_lowercase())
}

#[test]
fn channels_from_names_and_addresses() {
    for text in [
        "midudev",
        " @Midudev ",
        "https://www.twitch.tv/midudev",
        "twitch.tv/midudev/videos",
        "https://www.twitch.tv/popout/midudev/chat?popout=",
    ] {
        assert_eq!(channel(text).as_deref(), Some("midudev"), "{text}");
    }
    for text in [
        "",
        "dos palabras",
        "a\r\nJOIN #otro",
        "https://example.com/midudev",
        &"a".repeat(26),
    ] {
        assert_eq!(channel(text), None, "{text:?}");
    }
}

/// Talks to Twitch for real, so it never runs on its own.
#[test]
#[ignore = "Requires the network"]
fn a_guest_joins_a_public_channel() {
    use chat::{ChatEvent, ChatStatus};
    let (events, received) = async_channel::bounded(64);
    let _chat = chat::connect(std::sync::Arc::new(api::Client::guest()), "twitch".into(), events);
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < limit {
        match received.try_recv() {
            Ok(ChatEvent::Status(ChatStatus::Connected)) => return,
            Ok(ChatEvent::Status(ChatStatus::Disconnected(error))) => panic!("{error}"),
            _ => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    panic!("Twitch did not confirm the channel");
}
