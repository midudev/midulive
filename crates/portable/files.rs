//! Reserve the name and open the file in one operation, even across instances.
use std::{
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

#[cfg(windows)]
fn timestamp() -> io::Result<String> {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    Ok(format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    ))
}

#[cfg(target_os = "linux")]
fn timestamp() -> io::Result<String> {
    gst::glib::DateTime::now_local()
        .and_then(|now| now.format("%Y-%m-%d %H-%M-%S"))
        .map(|s| s.to_string())
        .map_err(io::Error::other)
}

pub fn create_mp4(dir: &Path) -> io::Result<(File, PathBuf)> {
    reserve(dir, &timestamp()?)
}

fn reserve(dir: &Path, stamp: &str) -> io::Result<(File, PathBuf)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    for n in 1..=10_000 {
        let suffix = if n == 1 { String::new() } else { format!(" ({n})") };
        let path = dir.join(format!("Midulive {stamp}{suffix}.mp4"));
        match options.open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "No available recording name",
    ))
}

#[test]
fn parallel_recordings_never_replace_existing_files() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let first = dir.path().join("Midulive existing.mp4");
    std::fs::write(&first, b"saved")?;
    std::thread::scope(|scope| {
        let workers = (0..8)
            .map(|_| scope.spawn(|| reserve(dir.path(), "existing")))
            .collect::<Vec<_>>();
        let mut names = std::collections::HashSet::new();
        for worker in workers {
            let (_file, name) = worker.join().unwrap().unwrap();
            assert!(names.insert(name));
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(_file.metadata().unwrap().permissions().mode() & 0o077, 0);
            }
        }
    });
    assert_eq!(std::fs::read(first)?, b"saved");
    Ok(())
}
