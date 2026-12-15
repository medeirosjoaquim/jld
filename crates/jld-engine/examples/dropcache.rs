//! Advise the kernel to discard clean pages. Success does not guarantee eviction.
#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::{fs, io, os::fd::AsRawFd, path::PathBuf};
    let root = std::env::args_os()
        .nth(1)
        .expect("usage: dropcache DIRECTORY");
    let mut dirs = vec![PathBuf::from(root)];
    let mut bytes = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                dirs.push(entry.path());
            } else if ty.is_file() {
                let file = fs::File::open(entry.path())?;
                // SAFETY: file owns the descriptor for the duration of this call.
                let rc = unsafe {
                    libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED)
                };
                if rc != 0 {
                    return Err(io::Error::from_raw_os_error(rc));
                }
                bytes += file.metadata()?.len();
            }
        }
    }
    println!("{bytes} bytes advised for eviction");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("dropcache requires Linux");
}
