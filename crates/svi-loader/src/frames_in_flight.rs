//! Three frames in flight instead of two (`SVI_FRAMES_IN_FLIGHT=3`, off
//! without it).
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets;
//! Ghidra through REA, tools/perf/binary/decomp/fence_ring_142474740.c):
//!
//! - +0x2474740, once a frame, puts the frame's fence in a ring of two
//!   (+0x75ddb60, `next & 1`; oldest +0x75ddb74, next +0x75ddb78) and then
//!   waits on every older one until only the frame just handed over is
//!   outstanding: the CPU makes frame N+1 while the GPU runs N, no more.
//!   Nothing else reads the ring or its counters.
//! - The same function cycles the frame's resource set (+0xa9437b0) through
//!   a count (+0xa9437b4) that render setup (+0x2478440) copies from
//!   +0xa94390c, which +0x22434a0 (the graphics settings) makes
//!   `byte[settings+0x20c] | 2`: two sets, or three when that byte is 1.
//!
//! Here the count becomes 3 (`mov eax, 3`), the ring four slots (`& 3`) in
//! the 32 bytes after the end of `.data` (zero, inside the section's last
//! page), the wait stops at two outstanding instead of one, and the oldest
//! is the first one not waited for (`mov edi, esi` made a nop: with one
//! outstanding both are the same). So frame N+1 is made while the GPU has
//! N-1 and N, each on a resource set of its own. Both sites are compared
//! before anything is written; if either differs, neither is written.

use crate::frame_rate::Patched;
use crate::resolution::{Site, matches};

/// `movzx eax, byte [rsi+20Ch] ; or eax, 2` before the store to +0xa94390c.
pub const SETS: Site = Site {
    at: 0x22435f2,
    what: "frame resource sets",
    bytes: &[0x0f, 0xb6, 0x86, 0x0c, 0x02, 0x00, 0x00, 0x83, 0xc8, 0x02],
};

/// The ring's push and wait, +0x2474779 to +0x24747ba.
pub const RING: Site = Site {
    at: 0x2474779,
    what: "frame fence ring",
    bytes: &[
        0x48, 0x8d, 0x1d, 0xe0, 0x93, 0x16, 0x05, // lea rbx, [ring]
        0x89, 0xf0, // mov eax, esi
        0x8d, 0x6e, 0x01, // lea ebp, [rsi+1]
        0x83, 0xe0, 0x01, // and eax, 1
        0x89, 0x2d, 0xea, 0x93, 0x16, 0x05, // mov [next], ebp
        0x29, 0xfd, // sub ebp, edi
        0x48, 0x89, 0x0c, 0xc3, // mov [rbx+rax*8], rcx
        0x83, 0xfd, 0x02, // cmp ebp, 2
        0x72, 0x21, // jb out
        0x89, 0xf8, // mov eax, edi
        0x83, 0xe0, 0x01, // and eax, 1
        0x48, 0x8b, 0x0c, 0xc3, // mov rcx, [rbx+rax*8]
        0x48, 0x83, 0xf9, 0xff, // cmp rcx, -1
        0x74, 0x07, // je
        0xb2, 0x01, // mov dl, 1
        0xe8, 0xa1, 0xc2, 0xb3, 0x02, // call wait
        0xff, 0xc7, // inc edi
        0xff, 0xcd, // dec ebp
        0x83, 0xfd, 0x01, // cmp ebp, 1
        0x77, 0xe1, // ja loop
        0x89, 0xf7, // mov edi, esi
    ],
};

/// The new ring: four slots of 8 bytes after `.data`'s end (+0xabce398).
pub const CAVE: usize = 0xabce3a0;
const CAVE_LEN: usize = 32;

pub fn asked() -> bool {
    std::env::var_os("SVI_FRAMES_IN_FLIGHT").is_some_and(|v| v == "3")
}

/// The ring's bytes with the changes, for the ring at `cave` (image offset).
pub fn ring_code(cave: usize) -> Option<Vec<u8>> {
    let mut code = RING.bytes.to_vec();
    let disp = i32::try_from(cave as i64 - (RING.at as i64 + 7)).ok()?;
    code[3..7].copy_from_slice(&disp.to_le_bytes());
    code[0x0e] = 3; // and eax, 3
    code[0x1d] = 3; // cmp ebp, 3
    code[0x24] = 3; // and eax, 3
    code[0x3c] = 2; // cmp ebp, 2
    code[0x3f..0x41].copy_from_slice(&[0x66, 0x90]); // nop
    Some(code)
}

/// `mov eax, 3` and a 5-byte nop.
pub const SETS_CODE: [u8; 10] = [0xb8, 0x03, 0x00, 0x00, 0x00, 0x0f, 0x1f, 0x44, 0x00, 0x00];

/// Applies the patch if asked for; a line in the log and on standard output.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    if !asked() {
        return;
    }
    let done = (|| {
        // SAFETY: the caller's promise.
        let found = unsafe { [matches(base, size, &SETS), matches(base, size, &RING)] };
        if let Some(bad) = found.into_iter().find(|f| *f != Patched::Done) {
            return bad;
        }
        if CAVE + CAVE_LEN > size {
            return Patched::Failed("the new ring is outside the image");
        }
        // SAFETY: inside the image (checked above), in `.data`'s last page.
        let cave = unsafe { std::slice::from_raw_parts((base + CAVE) as *const u8, CAVE_LEN) };
        if cave.iter().any(|b| *b != 0) {
            return Patched::Failed("the bytes after .data are not zero");
        }
        let Some(ring) = ring_code(CAVE) else {
            return Patched::Failed("the new ring is out of reach");
        };
        // SAFETY: the caller's promise; both compared above.
        unsafe {
            for (site, code) in [(&SETS, &SETS_CODE[..]), (&RING, &ring[..])] {
                let w = crate::resolution::write(base, size, site, code);
                if w != Patched::Done {
                    return w;
                }
            }
        }
        Patched::Done
    })();
    match done {
        Patched::Done => {
            tracing::info!("frames in flight: 3 (frame resource sets 3, fence ring of 4 at {CAVE:#x})");
            println!("frames in flight: 3 (the title's own limit of 2 patched)");
        }
        other => {
            tracing::warn!(?other, "frames in flight: not patched, left at 2");
            println!("frames in flight: not patched ({other:?}), left at 2");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_code_changes_only_the_five_places() {
        let code = ring_code(CAVE).unwrap();
        assert_eq!(code.len(), RING.bytes.len());
        // lea rbx, [rip+disp] lands on the cave.
        let disp = i32::from_le_bytes(code[3..7].try_into().unwrap());
        assert_eq!((RING.at as i64 + 7 + disp as i64) as usize, CAVE);
        // The original disp lands on the old ring (+0x75ddb60).
        let old = i32::from_le_bytes(RING.bytes[3..7].try_into().unwrap());
        assert_eq!(RING.at as i64 + 7 + old as i64, 0x75ddb60);
        let changed: Vec<usize> = (0..code.len()).filter(|&i| code[i] != RING.bytes[i]).collect();
        assert_eq!(&changed[changed.len() - 6..], &[0x0e, 0x1d, 0x24, 0x3c, 0x3f, 0x40]);
        assert_eq!(&RING.bytes[0x0c..0x0f], &[0x83, 0xe0, 0x01]);
        assert_eq!(&RING.bytes[0x1b..0x1e], &[0x83, 0xfd, 0x02]);
        assert_eq!(&RING.bytes[0x22..0x25], &[0x83, 0xe0, 0x01]);
        assert_eq!(&RING.bytes[0x3a..0x3d], &[0x83, 0xfd, 0x01]);
    }
}
