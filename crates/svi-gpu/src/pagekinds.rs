//! `SVI_GPU_ONLY` (after Op-lite/victory-scarlett c45b43e, GPL-3.0; its
//! coder K's rule, trimmed to what modes 1 and `verify` need).
//!
//! The runtime (`svi-hle` `modules::pagekinds`) knows, from the title's
//! own page-state table (F24), which 64 KiB pages of its streaming region the
//! title keeps mapped for the GPU only, and registers [`set_runtime`].
//!
//! - unset / `0` (default): nothing here runs; every caller returns at once.
//! - `1`: a range lying wholly on such pages, each shown at this one address
//!   (no other title view of it but the pool's linear views, our own section
//!   windows and CPU-view addresses the title's table calls CPU-unmapped), is
//!   neither write-watched, guarded nor compared (`watch::writes`,
//!   `texture::unchanged`): the journal answers. Its host copies change only
//!   on known events, which note its blocks written in the journal: our own
//!   writes (DirectStorage, kernel reads, shader writes landing, buffer copies
//!   at submission) and mapping changes.
//! - `verify`: today's tracking stays; the pages it finds written on GPU-only
//!   pages are counted, with what of ours (the same known events) explains
//!   each. "missed" must stay 0 for mode 1 to be safe.
//!
//! Not ported from the source: the page-kinds meter (`SVI_PAGE_KINDS`),
//! the title's texture-level alloc/free hooks (F25: `level_allocated`, the
//! copy-lifetime half `SVI_GPU_ONLY_LIFETIME`, which is off by default
//! there too), the diagnostics-only safety net and linear-view check. A line
//! every 5 s says what the mode did.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const BLOCK: usize = 64 << 10;

/// 0 off (default), 1 on, 2 `verify`.
pub fn gpu_only_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var("SVI_GPU_ONLY").ok().as_deref());
        match mode {
            1 => tracing::info!(
                "SVI_GPU_ONLY=1: pages the title keeps GPU-only (F24 table) are not write-watched, guarded or compared; their copies change on our own writes (dstorage, kernel reads, shader writes, buffer copies) and mapping changes"
            ),
            2 => tracing::info!("SVI_GPU_ONLY=verify: tracking as without it; writes found on GPU-only pages counted ('GPU-only pages' line every 5 s)"),
            _ => {}
        }
        mode
    })
}

fn parse_mode(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

/// What the runtime answers.
pub struct Runtime {
    /// Whether every 64 KiB page of `[at, at + len)` lies in the title's
    /// streaming region and is GPU-only by its table.
    pub gpu_only: fn(usize, usize) -> bool,
    /// For an address: 0 in the region's CPU view and CPU-unmapped by the
    /// title's table, 1 CPU-mapped there, 2 in the GPU view, 3 outside.
    pub cpu_view: fn(usize) -> u8,
    /// Our own whole-section windows (address, bytes): not the title's.
    pub our_views: fn() -> Vec<(usize, usize)>,
    /// The title's linear views of whole pool sections (address, bytes).
    pub linear_views: fn() -> Vec<(usize, usize)>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// The runtime's answers (once; with the mode off, nothing is kept). Starts
/// the 5 s line, which also reads the views again (not here: the caller may
/// hold the runtime's locks those take).
pub fn set_runtime(runtime: Runtime) {
    if gpu_only_mode() == 0 || RUNTIME.set(runtime).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("svi-gpuonly".into()).spawn(|| {
        let mut frame = crate::frame::current();
        loop {
            refresh_views();
            std::thread::sleep(std::time::Duration::from_secs(5));
            let now = crate::frame::current();
            line(now.saturating_sub(frame) as f64);
            frame = now;
        }
    });
}

fn table_gpu_only(at: usize, len: usize) -> bool {
    RUNTIME.get().is_some_and(|r| (r.gpu_only)(at, len))
}

/// Our views and the title's linear views, as last read (every 5 s): an
/// address there never disqualifies a range. One made since the last look
/// does, until the next (safe).
static OUR_VIEWS: std::sync::RwLock<Vec<(usize, usize)>> = std::sync::RwLock::new(Vec::new());
static LINEAR: std::sync::RwLock<Vec<(usize, usize)>> = std::sync::RwLock::new(Vec::new());
/// The lowest start and highest end of the linear views (a quick "not there").
static LINEAR_SPAN: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

fn refresh_views() {
    let Some(r) = RUNTIME.get() else { return };
    let ours = (r.our_views)();
    let linear = (r.linear_views)();
    LINEAR_SPAN[0].store(linear.iter().map(|v| v.0).min().unwrap_or(0), Relaxed);
    LINEAR_SPAN[1].store(linear.iter().map(|v| v.0 + v.1).max().unwrap_or(0), Relaxed);
    *OUR_VIEWS.write().unwrap_or_else(|e| e.into_inner()) = ours;
    *LINEAR.write().unwrap_or_else(|e| e.into_inner()) = linear;
}

fn within(views: &std::sync::RwLock<Vec<(usize, usize)>>, at: usize) -> bool {
    views.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, n)| (a..a + n).contains(&at))
}

fn near_linear(at: usize, len: usize) -> bool {
    let (lo, hi) = (LINEAR_SPAN[0].load(Relaxed), LINEAR_SPAN[1].load(Relaxed));
    lo < hi && at < hi && at.saturating_add(len) > lo
}

// ---- `SVI_GPU_ONLY=1` ----

/// Blocks answered without tracking since they were last taken whole (set on
/// entry, cleared when the block returns to tracking).
static UNTRACKED: crate::watch::Bits = crate::watch::Bits::new();

/// Since the start: [0] asks answered by the rule, [1] their bytes, [2] of
/// them guarded, [3] ns of the rule itself, [4] blocks entering, [5] blocks
/// returned to tracking, [6] known events noted (blocks): ours, [7] mapping
/// changes, [8] texture refreshes answered unchanged, [9] their bytes, [10]
/// texture compares answered without reading, [11] their bytes.
static UNTRACKED_N: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

/// Whether `[start, end)` lies wholly on pages the title keeps GPU-only, each
/// shown at this one address: no other title view of the page but a linear
/// view, one of ours, or a CPU-view address the title's table calls
/// CPU-unmapped (the title does not write through an address it unmapped).
pub(crate) fn exempt(start: usize, end: usize) -> bool {
    if gpu_only_mode() != 1 || start >= end {
        return false;
    }
    let Some(r) = RUNTIME.get() else {
        return false;
    };
    if !(r.gpu_only)(start, end - start) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if !crate::inplace::shown_twice(first, last) {
        return true;
    }
    for b in first..last {
        if !crate::inplace::shown_twice(b, b + 1) {
            continue;
        }
        for (other, real) in crate::inplace::other_views(b * BLOCK) {
            if !real || within(&OUR_VIEWS, other) || within(&LINEAR, other) {
                continue;
            }
            if (r.cpu_view)(other) != 0 {
                return false;
            }
        }
    }
    true
}

/// Notes the blocks of `[first, last)` not untracked yet as entering: noted
/// written whole once, so every copy takes them once more.
fn enter(first: usize, last: usize) -> bool {
    let entering: Vec<usize> = (first..last).filter(|&b| !UNTRACKED.any(b, b + 1)).collect();
    if entering.is_empty() {
        return false;
    }
    for &b in &entering {
        UNTRACKED.set(b);
    }
    crate::watch::note_known(&entering);
    UNTRACKED_N[4].fetch_add(entering.len() as u64, Relaxed);
    true
}

/// [`exempt`], counted, from `watch::writes`.
pub(crate) fn exempt_asked(start: usize, end: usize, guarded: bool) -> bool {
    let t = std::time::Instant::now();
    if !exempt(start, end) {
        return false;
    }
    enter(start / BLOCK, end.div_ceil(BLOCK));
    UNTRACKED_N[0].fetch_add(1, Relaxed);
    UNTRACKED_N[1].fetch_add((end - start) as u64, Relaxed);
    if guarded {
        UNTRACKED_N[2].fetch_add(1, Relaxed);
    }
    UNTRACKED_N[3].fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
    true
}

/// `watch::writes` goes today's way for blocks `[first, last)`: those that
/// were untracked and are no longer under the rule return, noted whole once.
pub(crate) fn returned(first: usize, last: usize) {
    if !UNTRACKED.any(first, last) {
        return;
    }
    let back: Vec<usize> = UNTRACKED.set_in(first, last).filter(|&b| !exempt(b * BLOCK, (b + 1) * BLOCK)).collect();
    if back.is_empty() {
        return;
    }
    for &b in &back {
        UNTRACKED.clear(b);
    }
    crate::watch::note_known(&back);
    UNTRACKED_N[5].fetch_add(back.len() as u64, Relaxed);
}

/// What wrote, or changed what an address shows.
#[derive(Clone, Copy)]
pub(crate) enum Known {
    /// Our dstorage write, a kernel read for the title, a shader write
    /// landing, a buffer copy at submission.
    Ours = 0,
    Mapped = 1,
}

/// A known event on `[at, at + len)`: its untracked blocks are noted written
/// in the journal. An event at a linear view notes the GPU-view addresses
/// that show the same pages too.
pub(crate) fn known(kind: Known, at: usize, len: usize) {
    if gpu_only_mode() != 1 || len == 0 {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let mut blocks: Vec<usize> = UNTRACKED.set_in(first, last).collect();
    if near_linear(at, len) && within(&LINEAR, at) {
        for b in first..last {
            for (other, real) in crate::inplace::other_views(b * BLOCK) {
                if real && UNTRACKED.any(other / BLOCK, other / BLOCK + 1) {
                    blocks.push(other / BLOCK);
                }
            }
        }
    }
    if blocks.is_empty() {
        return;
    }
    crate::watch::note_known(&blocks);
    UNTRACKED_N[6 + kind as usize].fetch_add(blocks.len() as u64, Relaxed);
}

/// A texture refresh answered "unchanged" by the rule.
pub(crate) fn refresh_spared(size: usize) {
    UNTRACKED_N[8].fetch_add(1, Relaxed);
    UNTRACKED_N[9].fetch_add(size as u64, Relaxed);
}

/// Per host copy serial: the journal's asking at or before which its held
/// bytes were read.
static HELD_AT: std::sync::Mutex<Option<std::collections::HashMap<u64, u64>>> = std::sync::Mutex::new(None);

/// The host copy `serial` now holds bytes read at or after asking `at`.
pub(crate) fn held(serial: u64, at: u64) {
    if gpu_only_mode() != 1 {
        return;
    }
    HELD_AT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(serial, at);
}

/// A host copy went: its note goes.
pub(crate) fn copy_gone(serial: u64) {
    if gpu_only_mode() != 1 {
        return;
    }
    if let Some(h) = HELD_AT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        h.remove(&serial);
    }
}

/// `crate::texture::unchanged` for `[at, at + len)`, whose copy `serial`
/// holds bytes read at the asking noted by [`held`]: `Some(true)` if the
/// range is under the rule and nothing known wrote it since; `None`: compare.
pub(crate) fn unchanged_by_rule(at: usize, len: usize, serial: u64) -> Option<bool> {
    if gpu_only_mode() != 1 || !exempt(at, at + len) {
        return None;
    }
    let read = HELD_AT.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&serial).copied()?;
    let (first, last) = (at / BLOCK, (at + len).div_ceil(BLOCK));
    // Blocks entering are compared this time.
    if enter(first, last) || crate::watch::last_noted(first, last) > read {
        return None;
    }
    UNTRACKED_N[10].fetch_add(1, Relaxed);
    UNTRACKED_N[11].fetch_add(len as u64, Relaxed);
    Some(true)
}

// ---- `SVI_GPU_ONLY=verify` ----

/// Our own writers of title memory, the known events of mode 1.
#[derive(Clone, Copy)]
pub(crate) enum Ours {
    ListCopy = 0,
    Mapped = 1,
    Landing = 2,
    OurCopy = 3,
    KernelRead = 4,
    KernelPages = 5,
}
const OURS: usize = 6;
const OURS_NAMES: [&str; OURS] =
    ["buffer copies at submission", "mapping changes", "shader writes landing", "our copies / dstorage", "kernel reads", "dstorage pages"];

/// Per 64 KiB page: a count per writer of ours.
static OUR_WRITES: std::sync::Mutex<Option<std::collections::HashMap<usize, [u32; OURS]>>> = std::sync::Mutex::new(None);

/// One of our writers wrote, or is about to write, `[at, at + len)`.
pub(crate) fn ours(source: Ours, at: usize, len: usize) {
    if gpu_only_mode() != 2 || len == 0 {
        return;
    }
    let mut w = OUR_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let w = w.get_or_insert_with(Default::default);
    for p in at / BLOCK..at.saturating_add(len).div_ceil(BLOCK) {
        let e = w.entry(p).or_default();
        e[source as usize] = e[source as usize].wrapping_add(1);
    }
}

/// Since the start: written pages the tracking found on GPU-only pages; first
/// findings (nothing to compare with); missed (no write of ours since the
/// last finding: must be 0); explained by each writer of ours.
static VERIFY: [AtomicU64; 3 + OURS] = [const { AtomicU64::new(0) }; 3 + OURS];
static LAST_OURS: std::sync::Mutex<Option<std::collections::HashMap<usize, [u32; OURS]>>> = std::sync::Mutex::new(None);

/// The write tracking found these 64 KiB pages (`watch` page numbers) written.
pub(crate) fn found_written(pages: impl Iterator<Item = usize>) {
    if gpu_only_mode() != 2 {
        return;
    }
    for p in pages {
        let at = p * BLOCK;
        if !table_gpu_only(at, 1) {
            continue;
        }
        VERIFY[0].fetch_add(1, Relaxed);
        let o = OUR_WRITES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|w| w.get(&p).copied()).unwrap_or_default();
        let was = LAST_OURS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(p, o);
        match was {
            None => {
                VERIFY[1].fetch_add(1, Relaxed);
            }
            Some(wo) => match (0..OURS).find(|&i| wo[i] != o[i]) {
                Some(i) => {
                    VERIFY[3 + i].fetch_add(1, Relaxed);
                }
                None => {
                    let n = VERIFY[2].fetch_add(1, Relaxed);
                    if n < 16 {
                        tracing::warn!(
                            at = format_args!("{at:#x}"),
                            "SVI_GPU_ONLY=verify: a GPU-only page found written with no write of ours or mapping change since the last finding"
                        );
                    }
                }
            },
        }
    }
}

// ---- The line ----

fn line(frames: f64) {
    let f = frames.max(1.0);
    let mb = |b: u64| b as f64 / 1048576.0;
    match gpu_only_mode() {
        1 => {
            static LAST: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
            let v: Vec<u64> = UNTRACKED_N
                .iter()
                .zip(LAST.iter())
                .map(|(c, l)| {
                    let now = c.load(Relaxed);
                    now - l.swap(now, Relaxed)
                })
                .collect();
            tracing::info!(
                "GPU-only pages (SVI_GPU_ONLY=1), per frame over 5 s: asks answered by the rule (no write-watch ask, guard or compare) {:.1} ({:.1} MB; guarded {:.1}), the rule's own cost {:.3} ms; texture refreshes answered unchanged {:.1} ({:.1} MB), texture compares answered without reading {:.1} ({:.1} MB); in 5 s: blocks entering {}, returned to tracking {}; known events noted (blocks): ours {}, mapping changes {}",
                v[0] as f64 / f,
                mb(v[1]) / f,
                v[2] as f64 / f,
                v[3] as f64 / 1e6 / f,
                v[8] as f64 / f,
                mb(v[9]) / f,
                v[10] as f64 / f,
                mb(v[11]) / f,
                v[4],
                v[5],
                v[6],
                v[7],
            );
        }
        2 => {
            let v: Vec<u64> = VERIFY.iter().map(|c| c.load(Relaxed)).collect();
            let by: Vec<String> = (0..OURS).map(|i| format!("{} {}", OURS_NAMES[i], v[3 + i])).collect();
            tracing::info!(
                "GPU-only pages (SVI_GPU_ONLY=verify) since the start: written 64 KiB pages found by the write tracking on GPU-only pages {}, first findings {}, explained by our writers: {}; missed {} (must be 0)",
                v[0],
                v[1],
                by.join(", "),
                v[2],
            );
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn modes_parse() {
        assert_eq!(super::parse_mode(None), 0);
        assert_eq!(super::parse_mode(Some("0")), 0);
        assert_eq!(super::parse_mode(Some(" 1 ")), 1);
        assert_eq!(super::parse_mode(Some("verify")), 2);
        assert_eq!(super::parse_mode(Some("yes")), 0);
    }

    /// A known write is noted above every asking before it, on its pages only.
    #[test]
    fn known_notes_are_newest() {
        let before = crate::watch::asking_now();
        crate::watch::note_known(&[0x7fff_0001, 0x7fff_0002]);
        assert!(crate::watch::last_noted(0x7fff_0001, 0x7fff_0003) > before);
        assert_eq!(crate::watch::last_noted(0x7fff_0003, 0x7fff_0004), 0);
    }
}
