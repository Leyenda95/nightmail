//! Equi-X for the NightMail server, as a WebAssembly module with a minimal interface and no bindings generator.
//!
//! The caller (packages/core-ts/src/pow.ts) writes the challenge into the buffer at `challenge_ptr()` and, to check,
//! a 16-byte solution at `solutions_ptr()`; then calls `verify(len)` or `solve(len)`. One call at a time: the module
//! has one set of buffers, and JavaScript runs it on one thread.
//!
//! The NightMail proof-of-work rule on top of Equi-X (the challenge string and the effort check with SHA-256) is in
//! pow.ts, so that it lives next to the protocol and the module stays the plain Equi-X of the equix crate.

use std::ptr::{addr_of, addr_of_mut};

/// Longest challenge accepted. NightMail's is 68 bytes; Equi-X itself has no limit.
pub const MAX_CHALLENGE: usize = 256;
/// Bytes of one solution (8 items of 16 bits, little endian).
pub const SOLUTION_BYTES: usize = 16;
/// Most solutions one challenge can have (the equix crate's `SolutionArray`).
pub const MAX_SOLUTIONS: usize = 8;

static mut CHALLENGE: [u8; MAX_CHALLENGE] = [0; MAX_CHALLENGE];
static mut SOLUTIONS: [u8; SOLUTION_BYTES * MAX_SOLUTIONS] = [0; SOLUTION_BYTES * MAX_SOLUTIONS];

/// Where to write the challenge (`MAX_CHALLENGE` bytes).
#[unsafe(no_mangle)]
pub extern "C" fn challenge_ptr() -> *mut u8 {
    addr_of_mut!(CHALLENGE).cast()
}

/// Where to write the solution to check, and where `solve` writes the solutions found.
#[unsafe(no_mangle)]
pub extern "C" fn solutions_ptr() -> *mut u8 {
    addr_of_mut!(SOLUTIONS).cast()
}

fn challenge(len: u32) -> Option<&'static [u8]> {
    let len = usize::try_from(len).ok().filter(|&n| n <= MAX_CHALLENGE)?;
    // SAFETY: one call at a time (see the module comment), and nothing else holds a reference to the buffer.
    Some(unsafe { std::slice::from_raw_parts(addr_of!(CHALLENGE).cast::<u8>(), len) })
}

/// 1 if the 16 bytes at `solutions_ptr()` are a valid Equi-X solution of the first `len` bytes of the challenge
/// buffer, 0 if not (wrong solution, wrong order, a challenge HashX rejects, or `len` too long).
#[unsafe(no_mangle)]
pub extern "C" fn verify(len: u32) -> u32 {
    let Some(challenge) = challenge(len) else { return 0 };
    let mut solution = [0u8; SOLUTION_BYTES];
    // SAFETY: as in `challenge`.
    solution.copy_from_slice(unsafe { std::slice::from_raw_parts(addr_of!(SOLUTIONS).cast::<u8>(), SOLUTION_BYTES) });
    u32::from(equix::verify_bytes(challenge, &solution).is_ok())
}

/// Solves the first `len` bytes of the challenge buffer: writes every solution (0 to `MAX_SOLUTIONS`) one after the
/// other at `solutions_ptr()` and returns how many. `u32::MAX` if HashX rejects the challenge (it happens for a few
/// challenges: change the nonce) or `len` is too long.
#[unsafe(no_mangle)]
pub extern "C" fn solve(len: u32) -> u32 {
    let Some(challenge) = challenge(len) else { return u32::MAX };
    let Ok(found) = equix::solve(challenge) else { return u32::MAX };
    // SAFETY: as in `challenge`.
    let out = unsafe { std::slice::from_raw_parts_mut(addr_of_mut!(SOLUTIONS).cast::<u8>(), SOLUTION_BYTES * MAX_SOLUTIONS) };
    for (i, solution) in found.iter().enumerate() {
        out[i * SOLUTION_BYTES..(i + 1) * SOLUTION_BYTES].copy_from_slice(&solution.to_bytes());
    }
    u32::try_from(found.len()).unwrap_or(u32::MAX)
}
