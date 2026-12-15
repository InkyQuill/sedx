use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::ptr::NonNull;

/// Use the host stdio buffer, as GNU sed does. Its block boundaries are
/// observable when a script reads the output file before execution ends.
pub(super) struct SideWriter(NonNull<libc::FILE>);

// SAFETY: The stream has a single owner and all I/O requires exclusive access.
unsafe impl Send for SideWriter {}

impl SideWriter {
    pub(super) fn new(file: File) -> io::Result<Self> {
        // SAFETY: The descriptor is open for writing. fdopen takes ownership
        // only on success and does not reopen or truncate the file.
        let stream = unsafe { libc::fdopen(file.as_raw_fd(), c"wb".as_ptr()) };
        let stream = NonNull::new(stream).ok_or_else(io::Error::last_os_error)?;
        let _ = file.into_raw_fd();
        Ok(Self(stream))
    }
}

impl Write for SideWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // SAFETY: The owned stream is open and bytes points to bytes.len() bytes.
        let written =
            unsafe { libc::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), self.0.as_ptr()) };
        if written != bytes.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: The owned stream remains open until Drop.
        if unsafe { libc::fflush(self.0.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for SideWriter {
    fn drop(&mut self) {
        // SAFETY: This is the sole owner of the stream and closes it once.
        unsafe { libc::fclose(self.0.as_ptr()) };
    }
}
