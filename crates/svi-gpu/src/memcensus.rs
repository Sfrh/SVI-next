//! Where the process's memory is, every ten seconds on a thread of its own
//! (`SVI_MEM_CENSUS=0`: never): the committed bytes of every region of
//! the address space by type (private, mapped sections, images) and by
//! place (below 2^37, where title memory and its upload arenas lie, and
//! above, ours: the heap, the driver, DLLs), beside what the system counts
//! for the card (its own memory and the PC's memory it uses) and our own
//! counters of host copies. One `VirtualQuery` walk: some milliseconds.

use std::sync::atomic::Ordering;

/// Title memory and its arenas lie below this (`upload.rs`, xmem's ranges).
const TITLE_END: usize = 1 << 37;

/// Committed bytes: [private, mapped, image] below [`TITLE_END`], then above.
fn walk() -> [[u64; 3]; 2] {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut out = [[0u64; 3]; 2];
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size; any address may be asked.
        if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
            break;
        }
        let (base, size) = (info.BaseAddress as usize, info.RegionSize);
        if info.State == MEM_COMMIT {
            let kind = match info.Type {
                MEM_MAPPED => 1,
                MEM_IMAGE => 2,
                _ => 0,
            };
            out[usize::from(base >= TITLE_END)][kind] += size as u64;
        }
        match base.checked_add(size) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    out
}

/// Private committed bytes above [`TITLE_END`] by allocation (`AllocationBase`):
/// a line of the totals by the pages' kind (write-combined, uncached, plain,
/// code) and by the allocation's size, and the largest allocations. Upload
/// heaps of D3D12 are write-combined; the driver's own memory is plain.
fn owners() -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_NOCACHE, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let mut by: std::collections::HashMap<usize, (u64, u32)> = std::collections::HashMap::new();
    let mut at = TITLE_END;
    loop {
        // SAFETY: as in `walk`.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: as in `walk`.
        if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
            break;
        }
        let (base, size) = (info.BaseAddress as usize, info.RegionSize);
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            let e = by.entry(info.AllocationBase as usize).or_insert((0, info.Protect));
            e.0 += size as u64;
            e.1 |= info.Protect;
        }
        match base.checked_add(size) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    let kind = |p: u32| {
        if p & PAGE_WRITECOMBINE != 0 {
            0
        } else if p & PAGE_NOCACHE != 0 {
            1
        } else if p & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE) != 0 {
            3
        } else {
            2
        }
    };
    let class = |b: u64| match b >> 20 {
        0 => 0,
        1..16 => 1,
        16..64 => 2,
        64..256 => 3,
        _ => 4,
    };
    let (mut kinds, mut classes, mut counts) = ([0u64; 4], [0u64; 5], [0u32; 5]);
    let mut list: Vec<(u64, u32)> = by.values().copied().collect();
    for &(b, p) in &list {
        kinds[kind(p)] += b;
        classes[class(b)] += b;
        counts[class(b)] += 1;
    }
    list.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let mb = |b: u64| b >> 20;
    let top: Vec<String> = list.iter().take(12).map(|&(b, p)| format!("{}{}", mb(b), ["wc", "nc", "", "x"][kind(p)])).collect();
    // The sizes most allocations have (KiB and kind), with their count: a
    // driver's chunks of one size show here.
    let mut sizes: std::collections::HashMap<(u64, usize), u32> = std::collections::HashMap::new();
    for &(b, p) in &list {
        *sizes.entry((b >> 10, kind(p))).or_default() += 1;
    }
    let mut sizes: Vec<_> = sizes.into_iter().collect();
    sizes.sort_unstable_by(|a, b| (b.1 as u64 * b.0.0).cmp(&(a.1 as u64 * a.0.0)));
    let common: Vec<String> =
        sizes.iter().take(10).map(|&((k, c), n)| format!("{n}x{k}K{}", ["wc", "nc", "", "x"][c])).collect();
    format!(
        "private above 2^37 by pages: write-combined {} uncached {} plain {} code {}; by allocation size (MB, count):          under 1 MB {} ({}), 1-16 {} ({}), 16-64 {} ({}), 64-256 {} ({}), 256 and more {} ({}); largest: {}; most bytes by size: {}",
        mb(kinds[0]),
        mb(kinds[1]),
        mb(kinds[2]),
        mb(kinds[3]),
        mb(classes[0]),
        counts[0],
        mb(classes[1]),
        counts[1],
        mb(classes[2]),
        counts[2],
        mb(classes[3]),
        counts[3],
        mb(classes[4]),
        counts[4],
        top.join(", "),
        common.join(", "),
    )
}

/// Mapped views above [`TITLE_END`] by the file behind them (a section of
/// the page file has no name): committed and resident MB (one page in
/// sixteen of 64 KiB steps asked), largest first.
fn mapped_files() -> String {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::{K32GetMappedFileNameW, K32QueryWorkingSetEx};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const STEP: usize = 64 << 10;
    let mut by: std::collections::HashMap<String, [u64; 2]> = std::collections::HashMap::new();
    let mut at = TITLE_END;
    loop {
        // SAFETY: as in `walk`.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: as in `walk`.
        if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
            break;
        }
        let (base, size) = (info.BaseAddress as usize, info.RegionSize);
        if info.State == MEM_COMMIT && info.Type == MEM_MAPPED {
            let mut name = [0u16; 260];
            // SAFETY: our process, a buffer of the length given.
            let n = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), base as *const _, name.as_mut_ptr(), 260) };
            let name = if n == 0 { "(page file)".to_string() } else { String::from_utf16_lossy(&name[..n as usize]) };
            let name = name.rsplit(char::from(92u8)).next().unwrap_or("").to_string();
            let mut asked: Vec<[usize; 2]> = (base..base + size).step_by(STEP).map(|a| [a, 0]).collect();
            // SAFETY: our process; entries of two words, as the call fills them.
            unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) };
            let resident = asked.iter().filter(|a| a[1] & 1 != 0).count() as u64 * STEP as u64;
            let e = by.entry(name).or_default();
            e[0] += size as u64;
            e[1] += resident.min(size as u64);
        }
        match base.checked_add(size) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    let mut list: Vec<_> = by.into_iter().collect();
    list.sort_unstable_by(|a, b| b.1[1].cmp(&a.1[1]));
    list.iter().take(8).map(|(n, [c, r])| format!("{n} {} ({} in memory)", c >> 20, r >> 20)).collect::<Vec<_>>().join(", ")
}

/// The process's private bytes and working set.
fn process() -> [u64; 2] {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: a structure of the size given.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    [c.PrivateUsage as u64, c.WorkingSetSize as u64]
}

fn line() {
    let mb = |b: u64| b >> 20;
    let [[t_priv, t_map, _], [o_priv, o_map, o_img]] = walk();
    let [private, ws] = process();
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    let [card, shared] = groups.map_or([0, 0], |[own, shared]| [own[1], shared[1]]);
    tracing::info!(
        "memory census (MB): process private {} working set {}; committed below 2^37 (title memory, its arenas): private {} sections {}; \
         above (ours, the driver, DLLs): private {} sections {} images {}; the card's own in use {}, the PC's in use by the card {}; \
         host copies of title buffers span {}, texture staging {}",
        mb(private),
        mb(ws),
        mb(t_priv),
        mb(t_map),
        mb(o_priv),
        mb(o_map),
        mb(o_img),
        mb(card),
        mb(shared),
        mb(crate::shadow::live_span_bytes()),
        mb(crate::texture::live_staging_bytes()),
    );
    tracing::info!(
        "memory census, {}; the title's command lists alive {}; mapped above 2^37, MB: {}",
        owners(),
        crate::list::TITLE_LISTS.load(Ordering::Relaxed),
        mapped_files()
    );
    // What of ours is alive, by kind, where the book knows it (with
    // device-removed data on, built with diagnostics).
    #[cfg(feature = "diagnostics")]
    let kinds = crate::book::summary(14);
    #[cfg(not(feature = "diagnostics"))]
    let kinds: Vec<(String, bool, u64, u64)> = Vec::new();
    if !kinds.is_empty() {
        let parts: Vec<String> = kinds
            .iter()
            .map(|(k, sys, n, bytes)| format!("{k} [{}] {n}: {} MB", if *sys { "PC" } else { "card" }, bytes >> 20))
            .collect();
        tracing::info!("memory census, ours by kind: {}", parts.join("; "));
    }
}

/// Starts the census thread once.
pub(crate) fn start() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if std::env::var_os("SVI_MEM_CENSUS").is_some_and(|v| v == "0") || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("svi-mem-census".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            line();
        }
    });
}

#[cfg(test)]
mod tests {
    /// The walk finds this process's own image and some private memory
    /// above 2^37, and a committed private block where it was made.
    #[test]
    fn the_walk_counts_what_is_committed() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let before = super::walk();
        // SAFETY: a block of the test's own, freed below.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 64 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!at.is_null());
        let after = super::walk();
        let side = usize::from(at as usize >= super::TITLE_END);
        assert!(after[side][0] >= before[side][0] + (64 << 20) - (16 << 20), "the block is counted");
        assert!(after[1][2] > 0, "images are counted");
        assert!(super::owners().contains("largest: "), "the owners line is made");
        // SAFETY: ours.
        unsafe { VirtualFree(at, 0, MEM_RELEASE) };
    }
}
