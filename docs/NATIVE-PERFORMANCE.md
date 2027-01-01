# Windows beta and Linux alpha measurements

These are test builds from `perf-native`. The published Windows beta.1 is the reference executable. Linux had no previous release, so its comparisons switch one part of the pipeline on the same build. The macOS application has a separate build graph.

| Test archive | Source commit | SHA-256 of the archive inside the Actions download |
|---|---|---|
| [Windows x64 beta](https://github.com/midudev/midulive/actions/runs/53097172107/artifacts/18384553617) | [597d94b](https://github.com/midudev/midulive/tree/597d94b288152ece8b3ad6e57b588c1162750581) | `e7105b83251f8866459a0b5e1b0dc94574dccff8878c08d87f581b60c4f2a626` |
| [Ubuntu x64 alpha](https://github.com/midudev/midulive/actions/runs/53096474487/artifacts/18383379482) | [f7a5c8e](https://github.com/midudev/midulive/tree/f7a5c8eebef17850d1cc332bc582b7a50e314d28) | `af8b7a0526acf554d3a9f145049d31ee0c9f6d838182e40e34a3286a148cf4a0` |

Sign in to GitHub to download the temporary artifacts before January 8, 2027. Extract the outer Actions ZIP before checking the enclosed Windows ZIP or Linux tarball. The later Windows commit changes only Windows scheduling and its tests.

## Windows x64

Each Windows Server 2025 runner alternates five pairs of ten-second 1080p60 diagnostics. Both programs render the same animated two-layer scene with D3D11 WARP, software H.264 and AAC, and write an MP4. [The benchmark script](../windows/benchmark.ps1) reads process CPU time across all threads and divides by the number of encoded frames. CPU milliseconds can exceed elapsed milliseconds on a multicore machine. Each row gives medians within a single run, with beta.1 first.

| Candidate and run | CPU ms per frame | CPU change | Frames of 600 | Candidate range | Peak working set, MiB |
|---|---:|---:|---:|---:|---:|
| [e3eba82](https://github.com/midudev/midulive/actions/runs/53090746725) | 56.711 → 38.488 | −32.1% | 586 → 600 | 598–600 | 117.28 → 121.69 |
| [5a0851f](https://github.com/midudev/midulive/actions/runs/53091810623) | 56.529 → 37.057 | −34.4% | 591 → 600 | 600–600 | 117.38 → 121.68 |
| [656f12c](https://github.com/midudev/midulive/actions/runs/53092665571) | 67.148 → 46.849 | −30.2% | 474 → 600 | 600–600 | 117.20 → 121.70 |
| [867d4d7](https://github.com/midudev/midulive/actions/runs/53093702149) | 52.180 → 36.659 | −29.7% | 593 → 600 | 589–600 | 117.31 → 121.74 |
| [77dbd33](https://github.com/midudev/midulive/actions/runs/53094541008) | 45.669 → 32.760 | −28.3% | 590 → 600 | 600–600 | 117.56 → 121.77 |
| [e668226](https://github.com/midudev/midulive/actions/runs/53095237572) | 47.553 → 32.318 | −32.0% | 600 → 600 | 600–600 | 117.36 → 121.81 |
| [f7a5c8e](https://github.com/midudev/midulive/actions/runs/53096474457) | 55.511 → 39.804 | −28.3% | 564 → 594 | 590–600 | 117.27 → 121.71 |
| [597d94b](https://github.com/midudev/midulive/actions/runs/53097172107) | 57.055 → 37.846 | −33.7% | 595 → 600 | 578–600 | 117.28 → 121.73 |

Overlapping the software encoder and capture keeps at most one frame in flight. Peak memory rose by about 4–5 MiB. A late capture can miss a slot even if every submitted frame reaches the encoder. Check both the encoded count and the recording drop count.

The final scheduler can recover a presentation timestamp one tick behind at 30 fps or two ticks behind at 60 fps. Longer pauses skip to the current tick. This can preserve output cadence after a short scheduling delay. A missed source image cannot be reconstructed. The tests cover early wakeups, short interruptions, sustained overload and a jump following a long pause.

In the [597d94b run](https://github.com/midudev/midulive/actions/runs/53097172107), four of the five candidate recordings contained all 600 frames. The fifth encoded 578, with a maximum scheduling delay of 116 ms and a maximum frame processing time of 121 ms. These measurements do not establish sustained 60 fps on every host.

The same run isolates rendering work. Updating just the moving camera over a static desktop took 289 ms versus 931.5 ms for a full redraw and conversion (median of four 120-frame runs). The separate 720p test encoded 120 frames with two conversions for two distinct canvases. The D3D11 pool test verified all 120 BGRA and 120 NV12 surfaces after simulated reuse. These checks cover WARP. Physical GPU encoding and driver scheduling still need validation.

To repeat the comparison, follow [the Windows instructions](../windows/README.md#compare-two-builds) with both executables on the same machine. The workflow verifies the reference ZIP by SHA-256. The `windows-paired` artifact contains the observations in JSON.

## Linux x64

[The offline benchmark](../linux/src/tests.rs) warms up each path, rotates test order and measures three 360-frame recordings at 1080p60. NV12 starts with encoder-ready pixels. BGRx adds a desktop-like color conversion. Both use a synthetic moving pattern and CPU x264. The queued version allows conversion of the next frame to overlap encoding with a one-buffer queue. A real camera overlay still requires composition.

| Ubuntu 24.04 run and input | Serial → queued elapsed, ms | Elapsed change | Serial → queued CPU, ms | Single-source compositor elapsed / CPU, ms |
|---|---:|---:|---:|---:|
| [4e7baa8](https://github.com/midudev/midulive/actions/runs/53092497481) NV12 | 3,167 → 2,532 | −20.1% | 4,643 → 4,870 | 2,537 / 4,931 |
| [4e7baa8](https://github.com/midudev/midulive/actions/runs/53092497481) BGRx | 3,597 → 2,885 | −19.8% | 5,697 → 5,712 | 2,889 / 5,815 |
| [867d4d7](https://github.com/midudev/midulive/actions/runs/53093702173) NV12 | 2,614 → 2,216 | −15.2% | 3,661 → 3,894 | 2,236 / 4,037 |
| [867d4d7](https://github.com/midudev/midulive/actions/runs/53093702173) BGRx | 3,018 → 2,639 | −12.6% | 4,639 → 5,021 | 2,554 / 5,001 |
| [f7a5c8e](https://github.com/midudev/midulive/actions/runs/53096474487) NV12 | 2,773 → 2,371 | −14.5% | 4,027 → 4,507 | 2,415 / 4,667 |
| [f7a5c8e](https://github.com/midudev/midulive/actions/runs/53096474487) BGRx | 3,219 → 2,696 | −16.2% | 5,111 → 5,426 | 2,654 / 5,430 |

Each cell is a median. This measures offline throughput. The extra parallelism can increase total CPU time. A live session still targets the selected clock rate. For local reproduction, install the packages in [the Linux guide](../linux/README.md#development) and run the following from `linux/` on an idle machine.

```sh
cargo test --locked --release -- --ignored compare_single_source_paths --nocapture
cargo test --locked --release -- --ignored sustained_multistream_and_recording --nocapture
```

For a constrained-host check, prefix the offline benchmark with `taskset -c 0-1` on a host where those CPUs are available. During development, the fast audio generator sometimes filled its bounded queue before the pipeline had finished starting. The offline sinks now wait asynchronously for the first sample on both tracks. Live sources keep their existing timing. The regression test also checks startup with one packet of capacity per track.

## Local checks on Linux ARM64

These used isolated Linux containers, virtual displays, software encoding and local receivers. Measurements depend on the host and the workload.

- **CPU limits.** The offline benchmark completed with affinity restricted to one, two and four CPUs. With just one CPU, queuing the next frame did not improve throughput. Three additional passes on two CPUs completed all 72 offline recordings. Three live X11 recordings also produced all 300 frames in five seconds each.
- **X11 conversion cache.** Three alternating pairs per scene, each four seconds at 1920×1080 with Xvfb. Median CPU time fell from 2.73 to 2.53 s on an idle desktop and from 2.58 to 2.49 s with motion in a corner. Full motion took 3.78 s either way. The idle cache used about 6 MiB more peak memory. All 18 recordings had 240 frames and zero recording drops.
- **Standalone GTK preview.** In three pairs of three-second samples with Xvfb and the Cairo renderer, a static 640×360 test pattern needed one texture update instead of 46. Median CPU time per second fell from 59.2 to 9.6 ms. With a moving ball, both versions updated 47 times. Five longer pairs with recording active showed mixed CPU results, so the GTK pixel comparison only runs during standalone preview.
- **Repeated capture.** In 36 consecutive GTK/X11 recordings, the process had eight open descriptors and 5,216 KiB of shared memory after both the first and last stops. Total RSS went from 117 to 132 MiB. All 36 MP4 files decoded. Another 32 standalone preview cycles finished with eight descriptors and 5,160 KiB of shared memory, the same as after the first stop. In a [separate Windows test](https://github.com/midudev/midulive/actions/runs/53093702149), process handles settled at 333 from the 15th through the 55th recording.
- **Wayland.** A moving window on headless Sway with PipeWire and two PulseAudio test tones produced 3,600 decodable frames in 60 seconds with zero recording drops. A second 120-second run included 32 seconds with a static desktop. Motion resumed after the pause. All 7,200 frames decoded, with zero recording drops and 1 ms between the track ends. Both tones were detected after approximately 1.8–1.9 s. The virtual sinks can take about two seconds to wake. Check the first seconds on the intended devices.
- **Simultaneous output.** A 90-second recording and three local RTMP receivers shared one encode. Each receiver got 5,400 video packets and 4,218 audio packets in timestamp order. All 5,400 video frames decoded from the MP4. The tracks ended 1 ms apart.
- **Unavailable devices.** Without usable VA or NVIDIA encoders, automatic mode selected x264 and wrote 120 frames in two seconds. Explicitly requesting a missing plugin produced an error before a file was created. Removing the shared Wayland display ended the recording and closed the grant. Interrupting the portal backend returned an error and left a decodable partial MP4.

## Scope and safeguards

The native builds bound incoming RTMP control messages and fragmented data, omit stream keys and private paths from diagnostics, and create new recording files exclusively. Linux requests owner-only recording permissions. Both platforms prefer RTMPS. The Windows and Linux test archives carry the source commit and a checksum. They are unsigned.

At the time of testing, `cargo audit` reported no known vulnerabilities in the Windows and Linux lockfiles (105 and 170 dependencies respectively). Repeat with `cargo audit -f windows/Cargo.lock` and `cargo audit -f linux/Cargo.lock`. Installed drivers, system codecs, portal services and the network beyond local receivers are outside those checks. Test physical cameras and microphones, hardware H.264, hybrid GPUs, and sustained uploads on the intended machine before relying on 1080p60 for a show.
