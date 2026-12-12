//! Serial port to a Greaseweazle (USB CDC ACM): raw mode, reads with a timeout and
//! the "clear comms" line-coding trick (baud 10000, then 9600) that resets the
//! firmware's command stream.

#[cfg(not(unix))]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

/// Line coding that tells the firmware to drop the current command stream.
#[cfg(unix)]
const CLEAR_COMMS_BAUD: u32 = 10_000;
/// Normal line coding (the value is ignored by the firmware, USB runs at full speed).
#[cfg(unix)]
const NORMAL_BAUD: u32 = 9_600;

#[cfg(unix)]
pub use unix::Port;

#[cfg(not(unix))]
pub struct Port;

#[cfg(not(unix))]
impl Port {
    pub fn open(path: &Path) -> Result<Port, String> {
        Err(format!(
            "{}: Greaseweazle access is not supported on this platform yet",
            path.display()
        ))
    }
    pub fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
        unreachable!()
    }
    pub fn read_some(&mut self, _: &mut [u8], _: Duration) -> Result<usize, String> {
        unreachable!()
    }
    pub fn clear_comms(&mut self) -> Result<(), String> {
        unreachable!()
    }
}

impl Port {
    /// Read exactly `buf.len()` bytes, failing after `timeout` without progress.
    pub fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<(), String> {
        let mut got = 0;
        while got < buf.len() {
            let n = self.read_some(&mut buf[got..], timeout)?;
            if n == 0 {
                return Err("Greaseweazle: no answer (timeout)".into());
            }
            got += n;
        }
        Ok(())
    }
}

/// Serial devices that look like a Greaseweazle (USB 1209:4d69, product name
/// "Greaseweazle"), best guess first.
pub fn candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut out = Vec::new();
        let Ok(dir) = std::fs::read_dir("/sys/class/tty") else {
            return out;
        };
        let mut names: Vec<String> = dir
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("ttyACM"))
            .collect();
        names.sort();
        for name in names {
            let Ok(dev) = std::fs::canonicalize(format!("/sys/class/tty/{name}/device")) else {
                continue;
            };
            // `device` is the USB interface; the USB device with the ids is its parent.
            let Some(usb) = dev.parent() else { continue };
            let read = |f: &str| {
                std::fs::read_to_string(usb.join(f))
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_default()
            };
            let ids = read("idVendor") == "1209" && read("idProduct") == "4d69";
            if ids || read("product") == "greaseweazle" {
                out.push(PathBuf::from(format!("/dev/{name}")));
            }
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        let mut out: Vec<PathBuf> = std::fs::read_dir("/dev")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("cu.usbmodem"))
            })
            .collect();
        out.sort();
        out
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(unix)]
mod unix {
    use super::{CLEAR_COMMS_BAUD, NORMAL_BAUD};
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct Port {
        file: File,
        path: PathBuf,
    }

    impl Port {
        pub fn open(path: &Path) -> Result<Port, String> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let port = Port {
                file,
                path: path.to_path_buf(),
            };
            port.raw_mode()?;
            Ok(port)
        }

        fn err(&self, what: &str) -> String {
            format!(
                "{}: {what}: {}",
                self.path.display(),
                std::io::Error::last_os_error()
            )
        }

        fn raw_mode(&self) -> Result<(), String> {
            let fd = self.file.as_raw_fd();
            // SAFETY: plain termios calls on an fd we own; `t` is fully written by
            // tcgetattr before use.
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(fd, &mut t) != 0 {
                    return Err(self.err("tcgetattr"));
                }
                libc::cfmakeraw(&mut t);
                t.c_cflag |= libc::CLOCAL | libc::CREAD;
                t.c_cc[libc::VMIN] = 0;
                t.c_cc[libc::VTIME] = 0;
                if libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
                    return Err(self.err("tcsetattr"));
                }
            }
            Ok(())
        }

        #[cfg(target_os = "linux")]
        fn set_baud(&self, baud: u32) -> Result<(), String> {
            let fd = self.file.as_raw_fd();
            // SAFETY: termios2 ioctls with a struct the kernel fills/reads.
            unsafe {
                let mut t: libc::termios2 = std::mem::zeroed();
                if libc::ioctl(fd, libc::TCGETS2, &mut t) != 0 {
                    return Err(self.err("TCGETS2"));
                }
                t.c_cflag &= !libc::CBAUD;
                t.c_cflag |= libc::BOTHER;
                t.c_ispeed = baud;
                t.c_ospeed = baud;
                if libc::ioctl(fd, libc::TCSETS2, &t) != 0 {
                    return Err(self.err("TCSETS2"));
                }
            }
            Ok(())
        }

        #[cfg(target_os = "macos")]
        fn set_baud(&self, baud: u32) -> Result<(), String> {
            // IOSSIOSPEED = _IOW('T', 2, speed_t) with an 8-byte speed_t.
            const IOSSIOSPEED: libc::c_ulong = 0x8008_5402;
            let speed: libc::speed_t = baud as libc::speed_t;
            // SAFETY: the ioctl reads one speed_t.
            if unsafe { libc::ioctl(self.file.as_raw_fd(), IOSSIOSPEED, &speed) } != 0 {
                return Err(self.err("IOSSIOSPEED"));
            }
            Ok(())
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        fn set_baud(&self, _baud: u32) -> Result<(), String> {
            Ok(())
        }

        /// Reset the firmware's command stream and drop anything buffered.
        pub fn clear_comms(&mut self) -> Result<(), String> {
            let fd = self.file.as_raw_fd();
            // SAFETY: flushes on an fd we own.
            unsafe { libc::tcflush(fd, libc::TCOFLUSH) };
            self.set_baud(CLEAR_COMMS_BAUD)?;
            self.set_baud(NORMAL_BAUD)?;
            // SAFETY: as above.
            unsafe { libc::tcflush(fd, libc::TCIFLUSH) };
            // Reopen, as the host tools do: some stacks only settle after a close.
            let reopened = Port::open(&self.path)?;
            *self = reopened;
            Ok(())
        }

        pub fn write_all(&mut self, buf: &[u8]) -> Result<(), String> {
            self.file
                .write_all(buf)
                .map_err(|e| format!("{}: write: {e}", self.path.display()))
        }

        /// Read what is available (at least one byte), waiting up to `timeout`;
        /// 0 = timeout.
        pub fn read_some(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, String> {
            let mut pfd = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
            loop {
                // SAFETY: one pollfd we own.
                let r = unsafe { libc::poll(&mut pfd, 1, ms) };
                if r < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(self.err("poll"));
                }
                if r == 0 {
                    return Ok(0);
                }
                if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                    && pfd.revents & libc::POLLIN == 0
                {
                    return Err(format!("{}: device gone", self.path.display()));
                }
                return match self.file.read(buf) {
                    Ok(0) => Err(format!("{}: device gone", self.path.display())),
                    Ok(n) => Ok(n),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => Err(format!("{}: read: {e}", self.path.display())),
                };
            }
        }
    }
}
