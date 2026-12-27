//! Socket-loop deadline drivers shared by the userland network transport.
//!
//! The actual syscalls stay in `libnet`; this crate only decides when to poll,
//! when to wait and when a deadline expired, so the rules can be unit-tested
//! on the host (`libnet` itself has `test = false`).

#![no_std]

use libhttp::{io_deadline, remaining_min, Deadline, HttpError};

/// Result of polling a non-blocking socket operation.
pub enum Poll<T> {
    /// Operation completed with a value (bytes sent/received, or connected).
    Ready(T),
    /// Not ready yet; wait and retry.
    Pending,
    /// Peer/transport closed the operation.
    Closed,
}

/// Drive a connect poll loop until connected/closed or `total` expires.
pub fn connect<N, P, W>(total: Deadline, mut now: N, mut poll: P, mut wait: W) -> Result<(), HttpError>
where
    N: FnMut() -> Result<u64, HttpError>,
    P: FnMut() -> Poll<()>,
    W: FnMut(u32) -> Result<(), HttpError>,
{
    loop {
        let t = now()?;
        if total.expired_at(t) {
            return Err(HttpError::Timeout);
        }
        match poll() {
            Poll::Ready(()) => return Ok(()),
            Poll::Closed => return Err(HttpError::Connect),
            Poll::Pending => {}
        }
        let t = now()?;
        if total.expired_at(t) {
            return Err(HttpError::Timeout);
        }
        let rem = total.remaining_ms(t);
        if rem == 0 {
            return Err(HttpError::Timeout);
        }
        wait(rem)?;
    }
}

/// Drive one non-blocking I/O operation, bounded by the total and inactivity
/// deadlines (`idle_ms`).
pub fn io_ready<N, P, W>(
    total: Deadline,
    idle_ms: u32,
    mut now: N,
    mut poll: P,
    mut wait: W,
) -> Result<usize, HttpError>
where
    N: FnMut() -> Result<u64, HttpError>,
    P: FnMut() -> Result<Poll<usize>, HttpError>,
    W: FnMut(u32) -> Result<(), HttpError>,
{
    let start = now()?;
    let idle = io_deadline(start, total, idle_ms);
    loop {
        let t = now()?;
        // The whole-exchange deadline is checked before each poll, so even a
        // peer that keeps data flowing cannot extend the exchange (#870).
        if total.expired_at(t) || idle.expired_at(t) {
            return Err(HttpError::Timeout);
        }
        match poll()? {
            Poll::Ready(n) => return Ok(n),
            Poll::Closed => return Err(HttpError::Io),
            Poll::Pending => {}
        }
        let t = now()?;
        let rem = remaining_min(t, total, idle);
        if rem == 0 {
            return Err(HttpError::Timeout);
        }
        wait(rem)?;
    }
}

/// Write all of `buf` through a partial-write poller, respecting both deadlines.
pub fn write_all<N, P, W>(
    buf: &[u8],
    total: Deadline,
    idle_ms: u32,
    mut now: N,
    mut send: P,
    mut wait: W,
) -> Result<(), HttpError>
where
    N: FnMut() -> Result<u64, HttpError>,
    P: FnMut(&[u8]) -> Result<Poll<usize>, HttpError>,
    W: FnMut(u32) -> Result<(), HttpError>,
{
    let mut off = 0usize;
    while off < buf.len() {
        let n = io_ready(total, idle_ms, &mut now, || send(&buf[off..]), &mut wait)?;
        if n == 0 {
            return Err(HttpError::Io);
        }
        off += n;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    #[test]
    fn connect_times_out_at_the_connect_deadline() {
        let now = Cell::new(0u64);
        let mut waits = 0u32;
        let total = Deadline { at_ms: 250 };
        let result = connect(
            total,
            || Ok(now.get()),
            || Poll::<()>::Pending,
            |ms| {
                waits += 1;
                now.set(now.get() + ms as u64);
                Ok(())
            },
        );
        assert_eq!(result, Err(HttpError::Timeout));
        assert!(waits > 0);
        assert!(now.get() >= 250);
    }

    #[test]
    fn connect_closed_is_connect_error() {
        let result = connect(
            Deadline { at_ms: 100 },
            || Ok(0),
            || Poll::<()>::Closed,
            |_| Ok(()),
        );
        assert_eq!(result, Err(HttpError::Connect));
    }

    #[test]
    fn a_continuously_fed_stream_stops_at_the_total_deadline() {
        let now = Cell::new(0u64);
        let total = Deadline { at_ms: 100 };
        let mut reads = 0usize;
        loop {
            match io_ready(total, 1_000, || Ok(now.get()), || Ok(Poll::Ready(1)), |_| Ok(())) {
                Ok(1) => {
                    reads += 1;
                    now.set(now.get() + 10);
                }
                Ok(_) => panic!("unexpected size"),
                Err(HttpError::Timeout) => break,
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert_eq!(reads, 10);
    }

    #[test]
    fn idle_timeout_is_shorter_than_the_total() {
        let now = Cell::new(0u64);
        let result = io_ready(
            Deadline { at_ms: 10_000 },
            50,
            || Ok(now.get()),
            || Ok(Poll::Pending),
            |ms| { now.set(now.get() + ms as u64); Ok(()) },
        );
        assert_eq!(result, Err(HttpError::Timeout));
        assert_eq!(now.get(), 50);
    }

    #[test]
    fn write_all_handles_partial_writes() {
        let mut written = 0usize;
        let buf = [7u8; 5];
        let result = write_all(
            &buf,
            Deadline { at_ms: 1_000 },
            100,
            || Ok(0),
            |chunk| {
                assert!(!chunk.is_empty());
                written += 1;
                Ok(Poll::Ready(1))
            },
            |_| Ok(()),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(written, 5);
    }

    #[test]
    fn write_all_stops_when_the_total_deadline_expires() {
        let now = Cell::new(0u64);
        let result = write_all(
            &[1u8; 100],
            Deadline { at_ms: 100 },
            1_000,
            || Ok(now.get()),
            |_| Ok(Poll::Pending),
            |ms| { now.set(now.get() + ms as u64); Ok(()) },
        );
        assert_eq!(result, Err(HttpError::Timeout));
    }
}
