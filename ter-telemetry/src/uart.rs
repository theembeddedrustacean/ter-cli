//! Text typed into a board's serial input, as the levels of its receive
//! line: 8 data bits, no parity, one stop bit (8N1), least significant bit
//! first, at a given baud rate.
//!
//! The line is driven high for [`LEAD_BITS`] bit times first, the idle a
//! receiver waits for before it takes a falling edge as a start bit, then
//! each byte's frame back to back, and it is released once the last stop
//! bit is over. Every edge falls on the nearest nanosecond to its bit
//! boundary, counted from the start of the step, so no error builds up
//! over a long text.

/// What the line does at a moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drive {
    Low,
    High,
    /// Nothing drives the line any more.
    Release,
}

impl Drive {
    pub fn as_str(self) -> &'static str {
        match self {
            Drive::Low => "low",
            Drive::High => "high",
            Drive::Release => "release",
        }
    }
}

/// Bit times of idle (high) before the first start bit: one frame's
/// worth, so a receiver that saw the line low first is idle again.
pub const LEAD_BITS: u64 = 10;

/// Bits per byte on the line: start, 8 data, stop.
pub const FRAME_BITS: u64 = 10;

/// The baud rate a step uses when it names none.
pub const DEFAULT_BAUD: u32 = 115_200;

/// The start of bit time `k`, in ns: `k` × 10⁹ / `baud`, to the nearest ns.
pub fn bit_ns(k: u64, baud: u32) -> u64 {
    let baud = u128::from(baud.max(1));
    ((u128::from(k) * 2_000_000_000 + baud) / (2 * baud)) as u64
}

/// How long typing `len` bytes holds the line, idle lead included, in ns.
pub fn span_ns(len: usize, baud: u32) -> u64 {
    bit_ns(LEAD_BITS + FRAME_BITS * len as u64, baud)
}

/// The line's levels for `bytes`, each with its time in ns from the start
/// of the step: only the changes, ending with the release.
pub fn steps(bytes: &[u8], baud: u32) -> Vec<(u64, Drive)> {
    let mut bits: Vec<(u64, Drive)> = vec![(0, Drive::High)];
    let mut k = LEAD_BITS;
    for &byte in bytes {
        bits.push((k, Drive::Low));
        for i in 0..8 {
            let one = (byte >> i) & 1 == 1;
            bits.push((k + 1 + i, if one { Drive::High } else { Drive::Low }));
        }
        bits.push((k + 9, Drive::High));
        k += FRAME_BITS;
    }
    bits.push((k, Drive::Release));
    let mut out: Vec<(u64, Drive)> = Vec::new();
    for (k, level) in bits {
        if out.last().is_some_and(|(_, last)| *last == level) {
            continue;
        }
        out.push((bit_ns(k, baud), level));
    }
    out
}

/// The text of a `type` step as bytes: `\r`, `\n`, `\t` and `\\` written
/// out as two characters are the one byte they stand for, so a plain or
/// single-quoted YAML string can end a line as a double-quoted one does.
/// Any other backslash is sent as it is.
pub fn unescape(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = match (bytes[i], bytes.get(i + 1)) {
            (b'\\', Some(b'r')) => Some(b'\r'),
            (b'\\', Some(b'n')) => Some(b'\n'),
            (b'\\', Some(b't')) => Some(b'\t'),
            (b'\\', Some(b'\\')) => Some(b'\\'),
            _ => None,
        };
        match escaped {
            Some(b) => {
                out.push(b);
                i += 2;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One bit at 115200 baud is 8680.56 ns.
    const L: u64 = LEAD_BITS;

    #[test]
    fn a_bit_at_115200_is_8_68_us_to_the_nearest_ns() {
        assert_eq!(bit_ns(1, 115_200), 8_681);
        assert_eq!(bit_ns(2, 115_200), 17_361);
        assert_eq!(bit_ns(10, 115_200), 86_806);
        // No drift: bit 1152 is 10 ms on the dot.
        assert_eq!(bit_ns(1_152, 115_200), 10_000_000);
        assert_eq!(span_ns(1, 115_200), bit_ns(20, 115_200));
    }

    #[test]
    fn a_is_idle_then_start_bit_lsb_first_then_stop_then_release() {
        // 'a' is 0x61, 0110_0001: sent 1,0,0,0,0,1,1,0.
        let b = |k: u64| bit_ns(L + k, 115_200);
        assert_eq!(
            steps(b"a", 115_200),
            vec![
                (0, Drive::High),
                (b(0), Drive::Low),  // start
                (b(1), Drive::High), // bit 0 = 1
                (b(2), Drive::Low),  // bits 1..4 = 0
                (b(6), Drive::High), // bits 5, 6 = 1
                (b(8), Drive::Low),  // bit 7 = 0
                (b(9), Drive::High), // stop
                (b(10), Drive::Release),
            ]
        );
        // In ns from the start of the step: bit k at k × 8680.56 ns.
        let times: Vec<u64> = steps(b"a", 115_200).iter().map(|(t, _)| *t).collect();
        assert_eq!(
            times,
            vec![
                0, 86_806, 95_486, 104_167, 138_889, 156_250, 164_931, 173_611
            ]
        );
    }

    #[test]
    fn carriage_return_is_0x0d() {
        // '\r' is 0x0D, 0000_1101: sent 1,0,1,1,0,0,0,0.
        let b = |k: u64| bit_ns(L + k, 115_200);
        assert_eq!(
            steps(b"\r", 115_200),
            vec![
                (0, Drive::High),
                (b(0), Drive::Low),
                (b(1), Drive::High),
                (b(2), Drive::Low),
                (b(3), Drive::High),
                (b(5), Drive::Low),
                (b(9), Drive::High),
                (b(10), Drive::Release),
            ]
        );
    }

    #[test]
    fn bytes_follow_back_to_back() {
        // A stop bit then the next start bit: high to low on the frame.
        let s = steps(b"\xff\xff", 115_200);
        let b = |k: u64| bit_ns(L + k, 115_200);
        assert_eq!(
            s,
            vec![
                (0, Drive::High),
                (b(0), Drive::Low),
                (b(1), Drive::High),
                (b(10), Drive::Low),
                (b(11), Drive::High),
                (b(20), Drive::Release),
            ]
        );
    }

    #[test]
    fn escapes_written_out_are_the_bytes_they_stand_for() {
        assert_eq!(unescape(r"go\r"), b"go\r");
        assert_eq!(unescape("go\r"), b"go\r");
        assert_eq!(unescape(r"a\nb\tc\\d"), b"a\nb\tc\\d");
        assert_eq!(unescape(r"a\x"), b"a\\x");
        assert_eq!(unescape("\\"), b"\\");
    }
}
