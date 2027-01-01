//! Media Foundation produces Annex B. FLV and MP4 both use AVC length prefixes.
use crate::engine::flv::{self, MediaPacket};
use anyhow::{Context, Result, ensure};

const MAX_PACKET: usize = 0xff_ffff - 10;

#[derive(Default)]
pub struct Avc {
    sps: Vec<u8>,
    pps: Vec<u8>,
    dirty: bool,
    started: bool,
    // Ranges into the current encoder buffer. Never retain the buffer itself.
    parts: Vec<std::ops::Range<usize>>,
}
impl Avc {
    pub fn packetize(
        &mut self,
        data: &[u8],
        timestamp: u32,
        mut send: impl FnMut(MediaPacket),
    ) -> Result<()> {
        ensure!(data.len() <= MAX_PACKET, "H.264 sample too large");
        self.parts.clear();
        let mut length = 0usize;
        let mut idr = false;
        let mut picture = false;
        let mut found = false;
        let mut markers = memchr::memmem::find_iter(data, &[0, 0, 1]).peekable();
        while let Some(marker) = markers.next() {
            let start = marker + 3;
            let mut end = markers.peek().copied().unwrap_or(data.len());
            while end > start && data[end - 1] == 0 {
                end -= 1;
            }
            if start == end {
                continue;
            }
            let nalu = &data[start..end];
            found = true;
            let kind = nalu[0] & 31;
            match kind {
                7 | 8 => {
                    ensure!(
                        (kind != 7 || nalu.len() >= 4) && nalu.len() <= u16::MAX as usize,
                        "Invalid H.264 parameter set"
                    );
                    let target = if kind == 7 { &mut self.sps } else { &mut self.pps };
                    if target != nalu {
                        target.clear();
                        target.extend_from_slice(nalu);
                        self.dirty = true;
                    }
                }
                1..=6 => {
                    idr |= kind == 5;
                    picture |= kind <= 5;
                    length += nalu.len() + 4;
                    ensure!(
                        length <= MAX_PACKET && self.parts.len() < 4096,
                        "Invalid H.264 sample"
                    );
                    self.parts.push(start..end);
                }
                _ => {}
            }
        }
        ensure!(found, "Expected Annex B from the H.264 encoder");
        if !picture || (!self.started && !idr) {
            return Ok(());
        }
        ensure!(
            !self.sps.is_empty() && !self.pps.is_empty(),
            "Missing H.264 SPS/PPS"
        );
        if self.dirty {
            let mut config = vec![1, self.sps[1], self.sps[2], self.sps[3], 0xff, 0xe1];
            for (i, group) in [&self.sps, &self.pps].into_iter().enumerate() {
                if i == 1 {
                    config.push(1);
                }
                config.extend_from_slice(&(group.len() as u16).to_be_bytes());
                config.extend_from_slice(group);
            }
            send(flv::video_sequence_header_track(&config, false, 0));
            self.dirty = false;
        }
        self.started = true;
        let packet = flv::video_frame_track(length, idr, timestamp, 0, false, 0, |out| {
            for range in &self.parts {
                out.extend_from_slice(&(range.len() as u32).to_be_bytes());
                out.extend_from_slice(&data[range.clone()]);
            }
            true
        })
        .context("H.264 frame exceeds the RTMP packet limit")?;
        send(packet);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sequence_changes_only_when_parameter_sets_change() {
        let mut avc = Avc::default();
        let mut packets = vec![];
        let access = [
            0, 0, 0, 1, 0x67, 100, 0, 42, 0, 0, 1, 0x68, 42, 0, 0, 0, 1, 0x65, 7, 0, 0,
        ];
        for t in [0, 33] {
            avc.packetize(&access, t, |p| packets.push(p)).unwrap();
        }
        assert_eq!(packets.len(), 3);
        assert!(packets[0].header);
        assert_eq!(
            &packets[0].data[5..],
            &[1, 100, 0, 42, 255, 225, 0, 4, 103, 100, 0, 42, 1, 0, 2, 104, 42]
        );
        assert_eq!(&packets[1].data[5..], &[0, 0, 0, 2, 101, 7]);
        assert_eq!(packets[2].ts_ms, 33);
        let mut changed = access;
        changed[7] = 41;
        avc.packetize(&changed, 66, |p| packets.push(p)).unwrap();
        assert!(packets[3].header);
    }
    #[test]
    fn rejects_damaged_or_incomplete_bitstreams() {
        for bytes in [&[1, 2][..], &[0, 0, 1, 103, 4], &[0, 0, 1, 101, 1]] {
            assert!(Avc::default().packetize(bytes, 0, |_| panic!()).is_err());
        }
    }
}
