# Midulive guide

## Getting started

1. Open **Settings → Stream** (`⌘,`), paste the stream key of each platform and turn it on. For Twitch and YouTube, **Connect** fills it in for you.
2. Add sources with **+** in the Sources panel. Drag them in the preview to move and resize (they snap to edges and center; hold `Shift` to resize freely). Right-click one to fit it to the canvas or center it.
3. Hold **Start Streaming** until it fills up (or press `⇧⌘S`). Stopping works the same way.

macOS asks for camera, microphone and screen recording permission the first time each one is used.

At 50 or 60 fps, **Eco preview** limits the preview to 30 fps while streaming and recording at the configured rate. Click the fps indicator in the status bar to turn it off for a full-rate preview.

## Shortcuts

| Keys | Action |
| --- | --- |
| `⇧⌘S` | Start / stop streaming |
| `⇧⌘R` | Start / stop recording |
| `⌘1` … `⌘9` | Switch scene |
| `⌘,` | Settings |
| `⌘Z` / `⇧⌘Z` | Undo / redo |
| `⌘C` / `⌘V` | Copy / paste a scene or source |
| Arrows | Nudge the selected source |
| `⌘+` / `⌘-` | Chat text size |

## Destinations

| Platform | Where to find the key | Notes |
| --- | --- | --- |
| YouTube | **Connect to YouTube**, or YouTube Studio → Go live | Supports HEVC |
| Twitch | **Connect to Twitch**, or Creator Dashboard → Settings → Stream | Up to 8500 kbps. Enhanced Broadcasting optional |
| Kick | Dashboard → Settings → Stream URL & Key | Use the server URL Kick gives you |
| Instagram | instagram.com → Create → Live video | Vertical. Audio is sent at 44.1 kHz, as Instagram requires |
| TikTok | LIVE Studio / LIVE Producer | Needs RTMP access on your account; paste the server URL too |
| X | Media Studio → Producer → Sources | Requires Premium |
| Facebook | [Live Producer](https://www.facebook.com/live/producer) → Streaming software | Up to 9000 kbps |
| LinkedIn | [Events Admin](https://www.linkedin.com/events-admin/?ownerType=member) → your event → Media Studio → Get key | Needs LinkedIn Live access. Paste the ingest URL too: both change with each event. 16:9 only, up to 1080p, 30 fps and 6000 kbps |

You can turn destinations on and off mid-stream. Turning one on connects it right away. Turning one off or removing it from **Settings → Stream** asks for confirmation first. Other destinations keep streaming. Disconnecting the last one ends the stream and leaves any local recording running.

The top and bottom bars show how many destinations are connected when only some are live. If none are connected, they show **Connecting**, **Reconnecting** or **Disconnected**. With automatic reconnection enabled, a dropped destination retries after 1, 2, 4 and 8 seconds, then every 10 seconds.

All the destinations on a canvas share one encode (except Twitch with Enhanced Broadcasting, which has its own), so its bitrate drops to the lowest limit among the ones turned on: with LinkedIn on, the whole horizontal canvas goes out at 6000 kbps at most.

**LinkedIn** shows a private preview when Midulive's signal arrives; nobody sees you until you click **Go live** in Media Studio. To finish, click **End live** there first, then stop streaming in Midulive.

## Vertical canvas

Turn it on in **Settings → Video** (1080×1920, 720×1280 or 4:5). It has its own position, crop and visibility for every source, and is encoded separately. In **Settings → Stream**, pick which destinations get it (Instagram and TikTok switch to it automatically). The top bar switches which canvas the preview shows and edits. Recording always uses the main canvas.

**YouTube horizontal and vertical at once**: **Settings → Stream → Add YouTube vertical** creates a second YouTube output with its own key. It can go out as a separate live stream (YouTube shows it in the Shorts feed) or as part of the same one: in YouTube Studio's vertical preview, choose **Encoder** and that second key, then click **Go live** once both signals arrive. Chat follows both streams in the same panel, your messages go to both and viewer counts add up.

## Twitch

- **Connect to Twitch** (Settings → Stream → Twitch) opens the browser to authorize Midulive; no password is ever typed in the app. The stream key, chat and stream info (title, category, tags, language) appear in the side panel.
- **Enhanced Broadcasting**: Twitch picks the qualities it wants for your Mac; Midulive encodes them all on the Media Engine and sends them over one connection. With **Dual Format** it also sends the vertical canvas.
- Choose **Test mode** before starting the stream. Twitch receives the stream (Enhanced Broadcasting included) but doesn't publish it or notify followers. Check the result in Twitch Inspector. Stop streaming to change this setting.
- Chat moderation commands (`/ban`, `/slow`, `/raid`…) autocomplete as you type.

## YouTube

**Connect to YouTube** (Settings → Stream → YouTube) signs in with your Google account, fills in the server and key, and adds the live chat to the side panel while a stream is live.

## Chat

- Click a message to show it on stream, with its author's picture and emojis. Click it again (or its ✕ in the preview) to hide it.
- The **Chat** source shows the latest Twitch and/or YouTube messages on the canvas, in one of several styles (bubbles, panel, transparent, light) with adjustable text, colors and spacing. Without a live chat, the preview shows sample messages that never go out on stream.
- Messages removed by moderators disappear from the canvas too.

## Effects and sources

- **Effects** for any source with an image: rounded or circular mask, border, shadow and **background removal** for cameras (no green screen).
- **Scenes** switch with a cut, fade or fade through black, from 150 ms to 1.5 s. Double-click one to rename it.
- **Browser source**: any `http(s)` URL or local HTML file, with a transparent background and custom CSS, at 10–60 fps. It only runs while visible in some scene. Page audio is not captured. Enable **Reduce FPS when idle** for mostly static pages. Leave it off for time-sensitive alerts, since lower sampling rates can delay or miss brief changes.
- **Window capture** also lists the windows you can't see right now, under **Fullscreen and hidden**: a fullscreen game, or a window on another desktop, keeps streaming while you are in Midulive. A minimized window shows its last frame until you open it again.
- **Scrolling text**: a ticker that loops across its box, with adjustable text, size, color, speed and direction. Put a **Color** source behind it for a banner.
- **Screen captures leave out macOS notifications** (banners and Notification Center), so a private message never shows up on stream or in a recording. You still see them. Turn it off in Settings → General.

## Recording

`⇧⌘R` starts or stops an MP4 recording. Choose **Same as stream** in **Settings → Recording** to reuse the stream's encoded video. Midulive writes periodic checkpoints so you can recover footage up to the last checkpoint after a crash or power cut.

Wait for **Recording saved** to confirm that the MP4 has finished closing. If a write fails or free disk space drops below 2 GB, REC stops and an alert stays on screen until dismissed. The file may be incomplete.

## Staying live

- **Adaptive bitrate**: if your upload can't keep up, the bitrate drops until the network recovers, then climbs back. A single slow destination drops frames without hurting the others.
- Cameras, microphones, screen and system audio captures reopen by themselves if macOS stops them or a device is unplugged. A lost encoder session is recreated without cutting the stream.
- **Pre-flight checks** warn about a muted or silent mic, a black source or a destination without a key.
- **Controls → Resync audio and video** flushes the send queues and restarts from a keyframe.
- The status bar shows GPU usage and whether compositing and encoding really run on the GPU and hardware. Click it for details and one-click fixes.

## Importing from OBS

With Midulive closed:

```sh
/Applications/Midulive.app/Contents/MacOS/midulive --import-obs --dry-run   # preview
/Applications/Midulive.app/Contents/MacOS/midulive --import-obs             # import
```

Imports the active OBS profile and scene collection: canvas, encoder, bitrates, recording folder, stream service, Aitum Multistream outputs, microphone and the main canvas's scenes and sources. Your previous settings are backed up first, and a report lists anything without an equivalent. `--obs-dir <folder>` reads another OBS installation.

## Files

- Settings: `~/Library/Application Support/Midulive/config.json` (permissions `600`: it holds your stream keys).
- Log: `~/Library/Logs/Midulive/midulive.log`.
