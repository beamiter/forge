//! Nonblocking child pipes shared by notebook cells and file transfers.
//! Callers supply their own retirement and timeout policy.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

pub(crate) trait PipeControl: Clone {
    fn check(&self) -> io::Result<()>;

    /// Policies that drain a retired process can check for a finite tail.
    /// Other policies (notebook cancellation) never need the extra poll.
    fn check_io(&self, _writer_closed: impl FnOnce() -> bool) -> io::Result<()> {
        self.check()
    }

    fn wrap<T: AsRawFd>(&self, inner: T) -> io::Result<ChildPipe<T, Self>> {
        let fd = inner.as_raw_fd();
        // SAFETY: inner owns the descriptor throughout both calls. Preserve
        // its other file status flags when enabling nonblocking I/O.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ChildPipe {
            inner,
            control: self.clone(),
        })
    }
}

pub(crate) struct ChildPipe<T, C> {
    // Notebook retirement drains a bounded tail directly from the descriptor.
    pub(crate) inner: T,
    pub(crate) control: C,
}

impl<T: AsRawFd, C: PipeControl> ChildPipe<T, C> {
    fn poll(&self, events: libc::c_short, timeout_ms: i32) -> io::Result<libc::c_short> {
        let mut poll = libc::pollfd {
            fd: self.inner.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: poll points to a single live descriptor owned by inner.
        if unsafe { libc::poll(&mut poll, 1, timeout_ms) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(poll.revents)
    }

    fn retry_io(
        &mut self,
        events: libc::c_short,
        mut op: impl FnMut(&mut T) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            self.control.check_io(|| {
                events == libc::POLLIN
                    && self
                        .poll(events, 0)
                        .is_ok_and(|flags| flags & libc::POLLHUP != 0)
            })?;
            match op(&mut self.inner) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // Keep checking retirement even if a descendant holds the pipe.
                    match self.poll(events, 10) {
                        Err(error) if error.kind() != io::ErrorKind::Interrupted => {
                            return Err(error)
                        }
                        _ => {}
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl<T: Read + AsRawFd, C: PipeControl> Read for ChildPipe<T, C> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.retry_io(libc::POLLIN, |pipe| pipe.read(buffer))
    }
}

impl<T: Write + AsRawFd, C: PipeControl> Write for ChildPipe<T, C> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.retry_io(libc::POLLOUT, |pipe| pipe.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
