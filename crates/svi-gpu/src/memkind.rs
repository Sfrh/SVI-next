//! What kind of memory the title asked for, region by region, and how many
//! bytes of each kind go up to the card and come back from it per frame.
//!
//! The console's `XMemVirtualAlloc` takes the memory's kind with its
//! protection (bits above the host's): GPU access (`0x800` none, `0x1000`
//! read-only, `0x2000` read-write, `0x4000..0x10000` execute), `0x20000`
//! coherent with the CPU's caches, `0x40000` not cached by the GPU, and the
//! host's `PAGE_WRITECOMBINE` (`0x400`). XMem flags with bit 1 clear are CPU
//! only. The host has no such memory; `svi-hle`'s xmem drops those bits
//! and tells this module ([`title_memory_kind`]). Counted only: nothing here
//! changes what is copied.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The kinds, in the order of the counters and the log line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// CPU write-combined, GPU not coherent ("garlic").
    Garlic,
    /// CPU cached, GPU coherent ("onion").
    Onion,
    /// CPU cached, GPU not coherent (neither flag).
    CachedGarlic,
    /// The GPU reads it only.
    GpuReadOnly,
    /// The GPU does not reach it (CPU-only XMem flags or no GPU access).
    CpuOnly,
    /// The GPU does not cache it (`PAGE_GRAPHICS_NOCACHE`, 0x40000): command
    /// buffers and fence writes, which the CPU must see at once (GDKX
    /// graphics-memory-overview).
    Uncached,
    /// Not told (the host's own, or other allocators).
    Unknown,
}

const KINDS: usize = 7;
const NAMES: [&str; KINDS] = ["garlic", "onion", "cached garlic", "GPU read-only", "CPU only", "GPU uncached", "unknown"];

impl Kind {
    /// The kind of a console protection and XMem flags.
    pub fn of(protect: u32, flags: u64) -> Kind {
        const GPU_NONE: u32 = 0x800;
        const GPU_READ: u32 = 0x1000 | 0x8000;
        const GPU_WRITE: u32 = 0x2000 | 0x4000 | 0x10000;
        const COHERENT: u32 = 0x2_0000;
        const WRITECOMBINE: u32 = 0x400;
        if flags & 2 == 0 || protect & (GPU_READ | GPU_WRITE) == 0 && protect & GPU_NONE != 0 {
            return Kind::CpuOnly;
        }
        if protect & GPU_WRITE == 0 && protect & GPU_READ != 0 {
            return Kind::GpuReadOnly;
        }
        const GPU_NOCACHE: u32 = 0x4_0000;
        if protect & GPU_NOCACHE != 0 {
            return Kind::Uncached;
        }
        if protect & COHERENT != 0 {
            Kind::Onion
        } else if protect & WRITECOMBINE != 0 {
            Kind::Garlic
        } else {
            Kind::CachedGarlic
        }
    }
}

/// Regions by start: (end, kind).
static REGIONS: RwLock<BTreeMap<usize, (usize, Kind)>> = RwLock::new(BTreeMap::new());

/// Where in the title each region was asked for ([`title_memory_site`]):
/// regions by start, (end, site number); sites by number (0: not told).
static SITE_REGIONS: RwLock<BTreeMap<usize, (usize, usize)>> = RwLock::new(BTreeMap::new());
static SITES: std::sync::Mutex<Vec<(String, Kind, u64)>> = std::sync::Mutex::new(Vec::new());
// Run AM: 64 filled up and the rest (2 GB, 0xae0000000 on) counted as not told.
const MOST_SITES: usize = 1024;
/// Per site since the last line: bytes the landing compared, of them found
/// changed, sent up, copied back.
static BY_SITE: [[AtomicU64; 4]; MOST_SITES] = [const { [const { AtomicU64::new(0) }; 4] }; MOST_SITES];

/// The title's code that asked for `[at, at + len)` (`site`: return
/// addresses in the title's image, innermost first) with console
/// protection `protect` and XMem `flags`. Counted only.
pub fn title_memory_site(at: usize, len: usize, protection: Option<(u32, u64)>, site: &str) {
    if len == 0 {
        return;
    }
    let kind = protection.map_or(Kind::Unknown, |(protect, flags)| Kind::of(protect, flags));
    let number = {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        if sites.is_empty() {
            sites.push(("not told".to_owned(), Kind::Unknown, 0));
        }
        let found = sites.iter().position(|(s, k, _)| s == site && *k == kind);
        let number = match found {
            Some(n) => n,
            None if sites.len() < MOST_SITES => {
                sites.push((site.to_owned(), kind, 0));
                sites.len() - 1
            }
            None => 0,
        };
        sites[number].2 += len as u64;
        number
    };
    // The title's transient render pool (+0x2473e20 asks for it, through
    // +0x5eb1fa0): see `shadow::pool_arena`.
    if site.contains("<0x2473eee<") {
        *RENDER_POOL.lock().unwrap_or_else(|e| e.into_inner()) = Some((at as u64, len as u64));
        tracing::info!(at = format_args!("{at:#x}"), len, "the title's render pool");
    }
    let end = at + len;
    let mut regions = SITE_REGIONS.write().unwrap_or_else(|e| e.into_inner());
    let stale: Vec<usize> = regions.range(..end).filter(|(_, (e, _))| *e > at).map(|(s, _)| *s).collect();
    for s in stale {
        regions.remove(&s);
    }
    regions.insert(at, (end, number));
}

/// The title's transient render pool, (start, length), the last one asked for.
static RENDER_POOL: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);

pub(crate) fn render_pool() -> Option<(u64, u64)> {
    *RENDER_POOL.lock().unwrap_or_else(|e| e.into_inner())
}

fn site_at(address: usize) -> usize {
    let regions = SITE_REGIONS.read().unwrap_or_else(|e| e.into_inner());
    match regions.range(..=address).next_back() {
        Some((_, &(end, site))) if address < end => site,
        _ => 0,
    }
}

/// What the landing compared outside every told region, by 256 MiB of
/// address (bits 28 to 39), since the last line.
static UNTOLD: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];

/// The landing compared `bytes` of title memory at `address` with what was
/// there before the submission; `changed`: they differ.
pub(crate) fn looked(address: usize, bytes: usize, changed: bool) {
    let site = site_at(address);
    if site == 0 {
        UNTOLD[address >> 28 & 4095].fetch_add(bytes as u64, Relaxed);
    }
    let by = &BY_SITE[site];
    by[0].fetch_add(bytes as u64, Relaxed);
    if changed {
        by[1].fetch_add(bytes as u64, Relaxed);
    }
}

/// The line by site: MB per frame compared, found changed, up and back, of
/// the sites with any, most compared first; the counters start again.
fn site_line(frames: f64) {
    let sites = SITES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut rows: Vec<(usize, [u64; 4])> = (0..MOST_SITES)
        .map(|i| (i, BY_SITE[i].each_ref().map(|c| c.swap(0, Relaxed))))
        .filter(|(_, c)| c.iter().any(|&v| v != 0))
        .collect();
    rows.sort_by_key(|(_, c)| std::cmp::Reverse(c[0] + c[2] + c[3]));
    let mb = |b: u64| b as f64 / 1e6 / frames;
    let parts: Vec<String> = rows
        .iter()
        .map(|(i, c)| {
            let (site, kind, total) = sites.get(*i).cloned().unwrap_or_else(|| ("?".to_owned(), Kind::Unknown, 0));
            format!(
                "[{site}] {} {} MB: compared {:.1} changed {:.1} up {:.1} back {:.1}",
                NAMES[kind as usize],
                total >> 20,
                mb(c[0]),
                mb(c[1]),
                mb(c[2]),
                mb(c[3])
            )
        })
        .collect();
    let mut untold: Vec<(usize, u64)> = (0..4096).map(|i| (i, UNTOLD[i].swap(0, Relaxed))).filter(|&(_, b)| b != 0).collect();
    untold.sort_by_key(|&(_, b)| std::cmp::Reverse(b));
    let untold: Vec<String> = untold.iter().take(6).map(|&(i, b)| format!("{:#x}: {:.1}", i << 28, mb(b))).collect();
    tracing::info!(
        "our copies of title memory in the PC's memory, MB by 256 MiB: {}",
        crate::shadow::pc_copies_by_region()
    );
    #[cfg(feature = "diagnostics")]
    tracing::info!("windows asked for without a length, by the root views that asked in their cell: {}", crate::shadow::unsized_windows_by_root());
    tracing::info!(
        "title memory by where the title asked for it ({} sites), MB per frame: {}; compared where not told, by 256 MiB: {}",
        sites.len(),
        parts.join("; "),
        untold.join(", ")
    );
}

/// The title asked for `[at, at + len)` with console protection `protect`
/// and XMem `flags`; `watched`: write-watched on the host.
pub fn title_memory_kind(at: usize, len: usize, protect: u32, flags: u64, watched: bool) {
    if len == 0 {
        return;
    }
    let kind = Kind::of(protect, flags);
    let end = at + len;
    let mut regions = REGIONS.write().unwrap_or_else(|e| e.into_inner());
    // ponytail: a new region replaces the ones it overlaps; regions are not
    // dropped when freed (the title's pools live for the whole run), so an
    // address reused by the host's own allocator keeps its old kind.
    let stale: Vec<usize> = regions.range(..end).filter(|(_, (e, _))| *e > at).map(|(s, _)| *s).collect();
    for s in stale {
        regions.remove(&s);
    }
    regions.insert(at, (end, kind));
    if watched {
        WATCHED[kind as usize].fetch_add(len as u64, Relaxed);
    }
}

/// The kind of the region holding `address`.
pub(crate) fn kind_at(address: usize) -> Kind {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    match regions.range(..=address).next_back() {
        Some((_, &(end, kind))) if address < end => kind,
        _ => Kind::Unknown,
    }
}

/// Whether what shaders write into garlic title memory stays on the card
/// (`SVI_WC_NO_BACK`, on; `=0`: copied back as before). Garlic is
/// write-combined for the CPU: the console's CPU writes it and does not read
/// it back (GDKX: a title reads GPU results only after a writeback flush and
/// a fence, from memory it can read fast), so nothing of what shaders wrote
/// there is snapshotted, compared or copied back (the RDNA4 fork's
/// `SVI_WC_NO_BACK`, after belorx_8: all 46 MB a frame of the copy-back
/// went there). Uncached memory (fences) is never garlic here.
fn no_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SVI_WC_NO_BACK").is_none_or(|v| v != "0"))
}

fn pc_too() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SVI_WC_NO_BACK_PC").is_none_or(|v| v != "0"))
}

/// Since the last line: shaders' writes [`stays_on_card`] left there, and
/// their declared bytes.
static LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
thread_local! {
    /// Where the shader writes being declared come from: 0 a root view (no
    /// size: all that is left of the buffer), 1 a view in a table, 2 other.
    pub(crate) static SOURCE: std::cell::Cell<usize> = const { std::cell::Cell::new(2) };
}

/// Since the last line: bytes declared once per list and copied back, by
/// [`SOURCE`].
static DECLARED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `len` bytes declared for the first time in a list, to be copied back.
pub(crate) fn declared(len: usize) {
    DECLARED[SOURCE.with(|s| s.get())].fetch_add(len as u64, Relaxed);
}

/// Since the last line: declared bytes [`stays_on_card`] sent back, by reason.
static REFUSED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Whether shaders' writes to `[address, address + len)` stay on the card
/// ([`no_back`]): all of it garlic, 64 KiB or more (the few results the
/// title's CPU does read are small), and its copy in the card's memory
/// (`carded`: a copy in the PC's memory is the card's side itself, which a
/// refresh writes over) with its memory write-watched (`watched`: a refresh
/// then sends up only the pages the CPU wrote, not title memory's older
/// bytes over the shaders').
pub(crate) fn stays_on_card(address: usize, len: usize, carded: bool, watched: bool) -> bool {
    if !no_back() {
        return false;
    }
    // Why the rest is copied back, bytes by reason: under 64 KiB, its copy
    // in the PC's memory, its memory not write-watched, not garlic.
    let refuse = |why: usize| {
        REFUSED[why].fetch_add(len as u64, Relaxed);
        false
    };
    if len < 64 << 10 {
        return refuse(0);
    }
    // Run AN: the title's transient render pool (+0x2473e20, 1.8 GB of
    // garlic, render targets aliased by lifetime) is larger than a card copy
    // may be here (512 MB), so its copy stays in the PC's memory and all
    // shaders write there was snapshotted, compared (169 MB a frame) and
    // copied back. Now it stays there too, write-watched, so only pages the
    // CPU writes go over it (run AO: frame median 135 ms against 154-176,
    // copying back 11 ms against ~38, pictures clean). `SVI_WC_NO_BACK_PC=0`:
    // copied back as before.
    if !carded && !pc_too() {
        return refuse(1);
    }
    if !watched {
        return refuse(2);
    }
    if kind_at(address) != Kind::Garlic || kind_at(address + len - 1) != Kind::Garlic {
        return refuse(3);
    }
    LEFT[0].fetch_add(1, Relaxed);
    LEFT[1].fetch_add(len as u64, Relaxed);
    true
}

/// Bytes sent up to the card, and copied back, per kind, since the last line.
static UP: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static BACK: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
/// Bytes of write-watched regions per kind, since the start.
static WATCHED: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// `bytes` of title memory at `address` were copied up to the card.
pub(crate) fn up(address: usize, bytes: u64) {
    if bytes != 0 {
        UP[kind_at(address) as usize].fetch_add(bytes, Relaxed);
        BY_SITE[site_at(address)][2].fetch_add(bytes, Relaxed);
    }
}

/// `bytes` were copied back into title memory at `address`.
pub(crate) fn back(address: usize, bytes: u64) {
    if bytes != 0 {
        BACK[kind_at(address) as usize].fetch_add(bytes, Relaxed);
        BY_SITE[site_at(address)][3].fetch_add(bytes, Relaxed);
    }
}

/// The line: MB per frame up and back by kind over `frames` frames, and
/// the write-watched MB by kind; the counters start again.
pub(crate) fn line(frames: f64) {
    site_line(frames);
    let mb = |b: u64| b as f64 / 1e6;
    let mut parts = Vec::new();
    for k in 0..KINDS {
        let (up, back) = (UP[k].swap(0, Relaxed), BACK[k].swap(0, Relaxed));
        let watched = WATCHED[k].load(Relaxed);
        if up | back | watched != 0 {
            parts.push(format!(
                "{} up {:.2} back {:.2} (watched {:.0} MB)",
                NAMES[k],
                mb(up) / frames,
                mb(back) / frames,
                mb(watched)
            ));
        }
    }
    let [n, left] = [0, 1].map(|i| LEFT[i].swap(0, Relaxed) as f64);
    tracing::info!(
        "title memory by kind, MB per frame: {}; shaders' writes left on the card in garlic (SVI_WC_NO_BACK=0: copied back): {:.0} ranges, {:.1} MB declared;          sent back instead, MB declared: under 64 KiB {:.1}, copy in the PC's memory {:.1}, not write-watched {:.1}, not garlic {:.1};          declared once per list and copied back, MB: root views {:.1}, views in tables {:.1}, other {:.1}",
        parts.join("; "),
        n / frames,
        mb(left as u64) / frames,
        mb(REFUSED[0].swap(0, Relaxed)) / frames,
        mb(REFUSED[1].swap(0, Relaxed)) / frames,
        mb(REFUSED[2].swap(0, Relaxed)) / frames,
        mb(REFUSED[3].swap(0, Relaxed)) / frames,
        mb(DECLARED[0].swap(0, Relaxed)) / frames,
        mb(DECLARED[1].swap(0, Relaxed)) / frames,
        mb(DECLARED[2].swap(0, Relaxed)) / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_the_console_protection() {
        // As the title asks (run foxhound-20261127-140514).
        assert_eq!(Kind::of(0x2404, 0x283), Kind::Garlic);
        assert_eq!(Kind::of(0x22004, 0x183), Kind::Onion);
        assert_eq!(Kind::of(0x2004, 0x283), Kind::CachedGarlic);
        assert_eq!(Kind::of(0x4, 0x181), Kind::CpuOnly);
        assert_eq!(Kind::of(0x801, 0x3), Kind::CpuOnly);
        assert_eq!(Kind::of(0x1004, 0x3), Kind::GpuReadOnly);
        assert_eq!(Kind::of(0x42404, 0x283), Kind::Uncached);
    }

    #[test]
    fn only_big_watched_garlic_stays_on_the_card() {
        if !no_back() {
            return; // `SVI_WC_NO_BACK=0`: nothing stays
        }
        let base = 0x7f10_0000_0000;
        title_memory_kind(base, 0x10_0000, 0x2404, 0x283, false);
        title_memory_kind(base + 0x10_0000, 0x10_0000, 0x22004, 0x183, false);
        title_memory_kind(base + 0x20_0000, 0x10_0000, 0x42404, 0x283, false);
        assert!(stays_on_card(base, 0x1_0000, true, true));
        assert!(!stays_on_card(base, 0x8000, true, true), "small: copied back");
        assert!(stays_on_card(base, 0x1_0000, false, true), "a copy in the PC's memory, watched (run AO)");
        assert!(!stays_on_card(base, 0x1_0000, true, false), "not watched");
        assert!(!stays_on_card(base + 0xf_0000, 0x2_0000, true, true), "runs into onion");
        assert!(!stays_on_card(base + 0x20_0000, 0x1_0000, true, true), "uncached: fences");
    }

    #[test]
    fn a_region_is_found_by_any_address_in_it() {
        let base = 0x7f00_0000_0000;
        title_memory_kind(base, 0x1_0000, 0x22004, 0x183, false);
        title_memory_kind(base + 0x1_0000, 0x1_0000, 0x2404, 0x283, false);
        assert_eq!(kind_at(base + 0xffff), Kind::Onion);
        assert_eq!(kind_at(base + 0x1_0000), Kind::Garlic);
        assert_eq!(kind_at(base + 0x2_0000), Kind::Unknown);
        // A new region over an old one replaces it.
        title_memory_kind(base, 0x2_0000, 0x4, 0x181, false);
        assert_eq!(kind_at(base + 0x1_8000), Kind::CpuOnly);
    }
}
