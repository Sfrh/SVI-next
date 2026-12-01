//! The pages of title memory that shaders stored to
//! (`svi_shader::emit::SLOT_WRITTEN`): one dword per 64 KiB of title
//! address space, in the card's own memory, raised by every store and
//! atomic operation of a translated shader to the stamp of the list it ran
//! in ([`stamp`]). Behind each submission the dwords of the pages it
//! declared written are copied into read-back memory ([`copy_pages`]); its
//! landing looks for what shaders wrote only in pages whose copied dword is
//! at least the least stamp of its lists, and of the landing before (dwords
//! only grow: a page below was stored to by none of them).
//!
//! Only with `SVI_MARK_WRITES=1`; otherwise shaders note nothing and
//! every declared range is looked through. `SVI_MARK_CHECK=1` looks
//! through the pieces left out too and counts those that had changed and
//! are not in title memory yet (there should be none).
//!
//! Runs AE to AG (2026-11-29), the table in card memory the CPU maps and
//! read through the mapping: the card's frame grew from ~65 to ~120-155 ms,
//! and some pieces an earlier flight changed were left out.

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use svi_shader::emit::WRITTEN_PAGES;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

struct Table {
    _buffer: ID3D12Resource,
    gpu: u64,
}

// SAFETY: a D3D12 object (free-threaded) that lives as long as the process.
unsafe impl Send for Table {}
unsafe impl Sync for Table {}

static TABLE: OnceLock<Option<Table>> = OnceLock::new();

/// Makes the table, once, and tells the translator to note stores when it
/// is there. Before the first translation (`pipeline::translate`).
pub(crate) fn ready() {
    TABLE.get_or_init(|| {
        if !std::env::var_os("SVI_MARK_WRITES").is_some_and(|v| v == "1") {
            return None;
        }
        let host = crate::host::host()?;
        // (A committed buffer starts zeroed.)
        let buffer = host.uav_buffer(u64::from(WRITTEN_PAGES) * 4)?;
        crate::host::name(&buffer, || "pages shaders stored to".into());
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        svi_shader::emit::set_mark_writes(true);
        tracing::info!("shaders note the pages they store to (SVI_MARK_WRITES=1)");
        Some(Table { _buffer: buffer, gpu })
    });
}

fn table() -> Option<&'static Table> {
    TABLE.get()?.as_ref()
}

/// The table's address on the card, for the root UAV of shaders that note.
pub(crate) fn gpu() -> Option<u64> {
    table().map(|t| t.gpu)
}

static NEXT: AtomicU32 = AtomicU32::new(1);

/// A stamp for a list opened now: greater than every one before, never 0.
pub(crate) fn stamp() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed).max(1)
}

thread_local! {
    static MARKED: Cell<bool> = const { Cell::new(false) };
}

/// While it lives, the writes this thread declares ([`marked`]) are those
/// of shaders that note every store (`HostShader::marks_writes`).
pub(crate) struct Marked(bool);

impl Marked {
    pub(crate) fn new(on: bool) -> Self {
        Marked(MARKED.replace(on && gpu().is_some()))
    }
}

impl Drop for Marked {
    fn drop(&mut self) {
        MARKED.set(self.0);
    }
}

/// Whether a write declared now on this thread is noted in the table.
pub(crate) fn marked() -> bool {
    MARKED.get()
}

/// A list of ours and its read-back buffer, reused once its landing is done.
struct Entry {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    buffer: ID3D12Resource,
    data: *const u32,
    bytes: u64,
}

// SAFETY: D3D12 objects are free-threaded; the entry is used by one thread
// at a time (the submitting one, then the landing one, then the pool).
unsafe impl Send for Entry {}

static POOL: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// The table's dwords of a submission's pages, copied behind it: runs of
/// pages (first, end, where their first dword is in the copy).
pub(crate) struct Copied {
    runs: Vec<(usize, usize, usize)>,
    entry: Option<Entry>,
}

// SAFETY: see `Entry`.
unsafe impl Send for Copied {}
unsafe impl Sync for Copied {}

impl Copied {
    /// The copied dword of `page`, if the submission's copy holds it (read
    /// once the submission has run).
    fn stamp(&self, page: usize) -> Option<u32> {
        let entry = self.entry.as_ref()?;
        let &(first, _, at) = self.runs.iter().find(|&&(first, end, _)| first <= page && page < end)?;
        // SAFETY: inside the mapping (the runs fit `bytes`); the copy into it
        // has run.
        Some(unsafe { entry.data.add(at + page - first).read_volatile() })
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            POOL.lock().unwrap_or_else(|e| e.into_inner()).push(entry);
        }
    }
}

/// A list that copies the table's dwords of the pages of `ranges` (title
/// address, end) into read-back memory, to run behind a submission's lists
/// in a call of its own (the table decays to the common state between
/// calls, and the copy sees every store of the calls before), and what
/// finds them there afterwards.
pub(crate) fn copy_pages(ranges: impl Iterator<Item = (usize, usize)>) -> Option<(ID3D12CommandList, Copied)> {
    let table = table()?;
    let mut pages: Vec<(usize, usize)> = ranges
        .filter(|&(a, e)| a < e)
        .map(|(a, e)| (a >> 16, ((e - 1) >> 16) + 1))
        .map(|(a, e)| (a.min(WRITTEN_PAGES as usize - 1), e.min(WRITTEN_PAGES as usize - 1)))
        .filter(|&(a, e)| a < e)
        .collect();
    if pages.is_empty() {
        return None;
    }
    pages.sort_unstable();
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut dwords = 0;
    for (a, e) in pages {
        match runs.last_mut() {
            Some(last) if a <= last.1 => {
                if e > last.1 {
                    dwords += e - last.1;
                    last.1 = e;
                }
            }
            _ => {
                runs.push((a, e, dwords));
                dwords += e - a;
            }
        }
    }
    let bytes = (dwords as u64 * 4).next_multiple_of(64 << 10);
    let host = crate::host::host()?;
    let pooled = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.iter().position(|e| e.bytes >= bytes).map(|i| pool.swap_remove(i))
    };
    // SAFETY: plain creation; the list is reset only after its last run
    // (an entry comes back to the pool when its landing is done); the
    // copies lie inside both buffers.
    unsafe {
        let entry = match pooled {
            Some(entry) => {
                entry.allocator.Reset().ok()?;
                entry.list.Reset(&entry.allocator, None).ok()?;
                entry
            }
            None => {
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
                let list: ID3D12GraphicsCommandList =
                    host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
                let buffer = host.read_back_buffer(bytes)?;
                crate::host::name(&buffer, || "pages shaders stored to, copied".into());
                let mut data = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut data)).ok()?;
                Entry { allocator, list, buffer, data: data.cast(), bytes }
            }
        };
        for &(first, end, at) in &runs {
            entry.list.CopyBufferRegion(&entry.buffer, at as u64 * 4, &table._buffer, first as u64 * 4, (end - first) as u64 * 4);
        }
        entry.list.Close().ok()?;
        let list: ID3D12CommandList = entry.list.cast().ok()?;
        COPIED.fetch_add(dwords as u64 * 4, Ordering::Relaxed);
        Some((list, Copied { runs, entry: Some(entry) }))
    }
}

fn check() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("SVI_MARK_CHECK") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SVI_MARK_CHECK").is_some_and(|v| v == "1"))
}

/// The least stamp of the landing before ([`Skip::new`]).
static LAST_LEAST: AtomicU32 = AtomicU32::new(0);

/// For a landing: the least stamp of its flights' lists and of the landing
/// before, the ranges (title address, end) declared by writes no table
/// notes, and the copies of the table behind its flights.
pub(crate) struct Skip {
    least: u32,
    unmarked: Vec<(usize, usize)>,
    copies: Vec<std::sync::Arc<Copied>>,
}

impl Skip {
    pub(crate) fn new(least: u32, unmarked: Vec<(usize, usize)>, copies: Vec<std::sync::Arc<Copied>>) -> Self {
        // A piece holds what an earlier flight wrote until a landing puts
        // it in (the compare starts from bytes taken before it ran).
        let before = LAST_LEAST.swap(least, Ordering::Relaxed);
        Skip { least: least.min(before), unmarked, copies }
    }

    /// The greatest stamp a copy holds for the page of title address `at`;
    /// `u32::MAX` for a page none holds.
    fn page_stamp(&self, at: usize) -> u32 {
        let page = at >> 16;
        self.copies.iter().filter_map(|c| c.stamp(page)).max().unwrap_or(u32::MAX)
    }
}

/// Pieces left out and their bytes; with [`check`], those of them found
/// changed.
static LEFT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Bytes of the table copied behind submissions.
static COPIED: AtomicU64 = AtomicU64::new(0);

/// With [`check`]: pieces left out that had changed (title address, the
/// page's stamp, the landing's least), the first few since the last line.
static MISSED: Mutex<Vec<(usize, u32, u32)>> = Mutex::new(Vec::new());

impl Skip {
    /// Whether the piece of title memory `[from, to)` (inside one 64 KiB
    /// page) can be left out: no unmarked write declared it and no list of
    /// the landing stored to its page. With [`check`] it is looked at
    /// anyway (`differs`), and counted if it changed.
    pub(crate) fn leaves(&self, from: usize, to: usize, differs: impl FnOnce() -> bool) -> bool {
        let stamp = self.page_stamp(from);
        if stamp >= self.least || self.unmarked.iter().any(|&(a, e)| a < to && from < e) {
            return false;
        }
        LEFT[0].fetch_add(1, Ordering::Relaxed);
        LEFT[1].fetch_add((to - from) as u64, Ordering::Relaxed);
        if check() && differs() {
            LEFT[2].fetch_add(1, Ordering::Relaxed);
            let mut missed = MISSED.lock().unwrap_or_else(|e| e.into_inner());
            if missed.len() < 8 {
                missed.push((from, stamp, self.least));
            }
            return false;
        }
        true
    }
}

/// For the frame-rate line.
pub(crate) fn log(frames: f64) {
    if gpu().is_none() {
        return;
    }
    let [pieces, bytes, missed] = [0, 1, 2].map(|i| LEFT[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let copied = COPIED.swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::info!(
        "pieces of 64 KiB no list of their landing stored to, left out of the look for what shaders wrote, per frame \
         (SVI_MARK_WRITES): {pieces:.0}, {:.1} MB; the table's pages copied behind submissions {:.1} KB; with \
         SVI_MARK_CHECK=1, of them found changed: {missed:.1}",
        bytes / 1e6,
        copied / 1e3
    );
    let missed = std::mem::take(&mut *MISSED.lock().unwrap_or_else(|e| e.into_inner()));
    if !missed.is_empty() {
        let text: Vec<String> = missed.iter().map(|(at, page, least)| format!("{at:#x} (page {page}, least {least})")).collect();
        tracing::info!("pieces left out that had changed: {}", text.join(", "));
    }
}
