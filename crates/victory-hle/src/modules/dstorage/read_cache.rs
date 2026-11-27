//! A read cache for DirectStorage's file requests, for a package on a hard
//! disk (`VICTORY_READ_CACHE_MIB=<n>`; off unless set). Ported from AnyBox
//! (`xcrdapi.read_cache_mib`, its `FileReads.cpp`), where on a 7200 rpm disk
//! it took loading from 2-7 MiB/s to 13-19 MiB/s and brought the first heavy
//! frame of the prologue from 6:00 to 5:30 (measured there, runs 94-95; it
//! read about twice the bytes the requests needed, and evicted a lot at
//! 512 MiB).
//!
//! The title's requests are about 24 KiB each, spread over its packages, and
//! the workers read them one by one, two dozen at a time: on a hard disk
//! every one of them is a seek. Here files are read in windows (64 KiB).
//! When the title submits a batch, the windows its file requests need are
//! planned in queue order, in chunks of up to 16 MiB of requests; in each
//! chunk the windows not cached yet are sorted by file and offset, windows
//! at most 256 KiB apart are read together (the gap with them) up to 8 MiB a
//! read, and a read that goes on where an earlier one of the same file ended
//! reads 1 MiB more ahead. The cache's own threads run those reads, up to 8
//! at a time each, high-priority queues' chunks first; the workers that run
//! the requests wait for their windows and copy from them. A request whose
//! windows were not planned (a queue that submitted itself, or more planned
//! than half the cache) reads them itself, through the cache. A request of
//! more than half a read (4 MiB) is read straight, as before. What is done,
//! in which order requests complete and when status entries are written do
//! not change: only where the bytes come from.
//!
//! The switches (read once): `VICTORY_READ_WINDOW_KIB` (64),
//! `VICTORY_READ_GAP_KIB` (256), `VICTORY_READ_RUN_KIB` (8192),
//! `VICTORY_READ_AHEAD_KIB` (1024), `VICTORY_READ_IN_FLIGHT` (8 reads a
//! thread), `VICTORY_READ_CACHE_THREADS` (2). Every 5 s with requests, a line
//! "dstorage read cache: last ..." says what it did.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Read-ahead streams remembered per file.
const STREAMS: usize = 8;
/// A worker that waited this long for a window reads its request straight.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    /// Bytes the cache holds (pinned windows aside).
    pub(super) cache: u64,
    pub(super) window: u64,
    /// Windows at most this far apart are read together.
    pub(super) gap: u64,
    /// The most one read covers.
    pub(super) run: u64,
    /// Read past a read that goes on where the last one of its file ended.
    pub(super) ahead: u64,
    /// Reads a cache thread has in flight.
    pub(super) in_flight: usize,
    pub(super) threads: usize,
}

impl Settings {
    /// The settings from the switches as `get` gives them; `None` when the
    /// cache is off.
    pub(super) fn parse(get: impl Fn(&str) -> Option<String>) -> Option<Settings> {
        let number = |name: &str, fallback: u64, least: u64, most: u64| {
            get(name).and_then(|v| v.trim().parse::<u64>().ok()).map_or(fallback, |n| n.clamp(least, most))
        };
        let cache = number("VICTORY_READ_CACHE_MIB", 0, 0, 16_384) << 20;
        if cache == 0 {
            return None;
        }
        // Whole 4 KiB, which the OS reads anyway.
        let window = (number("VICTORY_READ_WINDOW_KIB", 64, 4, 8192) << 10) / 4096 * 4096;
        Some(Settings {
            cache,
            window,
            gap: number("VICTORY_READ_GAP_KIB", 256, 0, 65_536) << 10,
            run: (number("VICTORY_READ_RUN_KIB", 8192, 4, 65_536) << 10).max(window),
            ahead: number("VICTORY_READ_AHEAD_KIB", 1024, 0, 65_536) << 10,
            in_flight: number("VICTORY_READ_IN_FLIGHT", 8, 1, 64) as usize,
            threads: number("VICTORY_READ_CACHE_THREADS", 2, 1, 16) as usize,
        })
    }

    /// Requested bytes of one planned chunk.
    fn chunk(&self) -> u64 {
        (self.cache / 32).clamp(1 << 20, 16 << 20)
    }

    /// Whether a request of `len` bytes is read straight, past the cache.
    fn straight(&self, len: u64) -> bool {
        len == 0 || len > self.run / 2
    }

    /// The bytes of window `index` of a file of `size` bytes.
    fn window_len(&self, size: u64, index: u64) -> u64 {
        self.window.min(size.saturating_sub(index * self.window))
    }
}

/// Consecutive runs of the sorted, distinct window numbers `windows`: two
/// join when at most `gap` windows lie between them and the run stays under
/// `most` windows. `(first, count)`; the windows between are in the run.
pub(super) fn plan_runs(windows: &[u64], gap: u64, most: u64) -> Vec<(u64, u64)> {
    let most = most.max(1);
    let mut runs = Vec::new();
    let Some((&first, rest)) = windows.split_first() else {
        return runs;
    };
    let (mut first, mut last) = (first, first);
    for &next in rest {
        if next - last - 1 <= gap && next - first < most {
            last = next;
            continue;
        }
        runs.push((first, last - first + 1));
        (first, last) = (next, next);
    }
    runs.push((first, last - first + 1));
    runs
}

/// A file as the cache reads it.
pub(super) struct Source {
    /// Ours, never used again for another file.
    pub(super) serial: u64,
    size: u64,
    /// A handle of the cache's threads.
    io: std::fs::File,
    /// Whether `io` was opened for overlapped reads.
    overlapped: bool,
}

/// What a request of a batch reads.
pub(super) struct Want {
    pub(super) source: Arc<Source>,
    pub(super) offset: u64,
    pub(super) len: u64,
}

/// A window of a file: its bytes once read (`None` while a read of it runs).
struct Window {
    data: Option<Arc<[u8]>>,
    len: u64,
    /// Its place in [`State::lru`] once read.
    stamp: u64,
    /// Read ahead or between requests, not asked for yet.
    unasked: bool,
}

/// One read a cache thread runs: of windows `first..first + owned.len()`,
/// of which it fills those marked (the others were there before).
struct Load {
    source: Arc<Source>,
    first: u64,
    owned: Vec<bool>,
}

#[derive(Default)]
struct State {
    windows: BTreeMap<(u64, u64), Window>,
    /// Windows read, oldest use first: stamp to key.
    lru: BTreeMap<u64, (u64, u64)>,
    stamp: u64,
    /// Bytes of every window, read or being read.
    bytes: u64,
    /// Bytes of windows planned and not read yet.
    planned: u64,
    /// Per file, where its last reads ended (window numbers; 0: none), and
    /// the next to replace.
    streams: HashMap<u64, ([u64; STREAMS], usize)>,
    /// Chunks to read, by the queues' classes (low, normal, high).
    chunks: [VecDeque<Vec<Load>>; 3],
}

impl State {
    /// Puts window `key` in, as being read, if it is not there: whether it was not.
    fn claim(&mut self, key: (u64, u64), len: u64, unasked: bool) -> bool {
        if self.windows.contains_key(&key) {
            return false;
        }
        self.windows.insert(key, Window { data: None, len, stamp: 0, unasked });
        self.bytes += len;
        true
    }

    /// Window `key`, being read, holds `data` now.
    fn fill(&mut self, key: (u64, u64), data: Arc<[u8]>) {
        self.stamp += 1;
        let stamp = self.stamp;
        if let Some(window) = self.windows.get_mut(&key) {
            window.data = Some(data);
            window.stamp = stamp;
            self.lru.insert(stamp, key);
        }
    }

    /// Window `key`, being read, could not be read: gone, so that whoever
    /// waits for it reads straight.
    fn fail(&mut self, key: (u64, u64)) {
        if let Some(window) = self.windows.remove(&key) {
            self.bytes -= window.len;
        }
    }

    /// Window `key`'s bytes if it is read, now the newest used; and its
    /// length if this is the first time it is asked for after being read
    /// ahead or between.
    fn take(&mut self, key: (u64, u64)) -> Option<(Arc<[u8]>, u64)> {
        self.stamp += 1;
        let stamp = self.stamp;
        let window = self.windows.get_mut(&key)?;
        let data = window.data.clone()?;
        self.lru.remove(&window.stamp);
        window.stamp = stamp;
        self.lru.insert(stamp, key);
        let unasked = if std::mem::take(&mut window.unasked) { window.len } else { 0 };
        Some((data, unasked))
    }

    /// Drops the oldest windows read until the cache holds at most `most`
    /// bytes (or only windows being read): the bytes dropped.
    fn evict(&mut self, most: u64) -> u64 {
        let mut dropped = 0;
        while self.bytes > most {
            let Some((_, key)) = self.lru.pop_first() else {
                break;
            };
            if let Some(window) = self.windows.remove(&key) {
                self.bytes -= window.len;
                dropped += window.len;
            }
        }
        dropped
    }
}

/// Since the last report.
#[derive(Default)]
struct Counts {
    requests: AtomicU64,
    request_bytes: AtomicU64,
    /// Requests whose windows were all read when they asked.
    hits: AtomicU64,
    straight: AtomicU64,
    /// Requests read straight after a window of theirs failed or took too long.
    fallbacks: AtomicU64,
    disk_reads: AtomicU64,
    disk_bytes: AtomicU64,
    /// Windows read ahead or between requests, and of them asked for later.
    unasked_bytes: AtomicU64,
    unasked_used: AtomicU64,
    evicted: AtomicU64,
    /// Requested bytes not planned (more than half the cache planned).
    unplanned: AtomicU64,
    /// Workers' time waiting for windows.
    waited_ns: AtomicU64,
}

pub(super) struct Cache {
    settings: Settings,
    state: Mutex<State>,
    /// A window was read (or failed).
    loaded: Condvar,
    /// A chunk to read.
    work: Condvar,
    counts: Counts,
    serials: AtomicU64,
}

/// The cache, its threads started on first use; `None` when it is off or no
/// thread of it could start.
pub(super) fn cache() -> Option<&'static Cache> {
    static CACHE: OnceLock<Option<&'static Cache>> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let settings = Settings::parse(|name| std::env::var(name).ok())?;
        let cache = Cache::start(settings)?;
        let s = &cache.settings;
        tracing::info!(
            mib = s.cache >> 20,
            window_kib = s.window >> 10,
            gap_kib = s.gap >> 10,
            run_kib = s.run >> 10,
            ahead_kib = s.ahead >> 10,
            in_flight = s.in_flight,
            threads = s.threads,
            straight_over_kib = s.run >> 11,
            "dstorage: file reads go through a read cache (VICTORY_READ_CACHE_MIB): a batch's windows are read sorted by file and offset, near ones together; completion order unchanged"
        );
        Some(cache)
    })
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// `(process, address, bytes, length, written out)`: an NTSTATUS,
    /// negative when a page of the range is not there or not writable.
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// Copies `data` into `out` through the kernel, as the read straight into it
/// would have written it: a destination the title's memory guards (or
/// another thread made read-only for a moment) fails the copy, as it fails a
/// read, instead of faulting here; nor does it fault into the GPU side's
/// guards (the caller opened them, `into_destination`).
fn kernel_copy(out: &mut [u8], data: &[u8]) -> std::io::Result<()> {
    /// `ERROR_NOACCESS`, what such a read fails with.
    const NO_ACCESS: i32 = 998;
    if data.is_empty() {
        return Ok(());
    }
    let mut written = 0;
    // SAFETY: `out` is ours to write, `data.len()` bytes of it; the kernel
    // checks the pages and writes nothing it cannot.
    let status = unsafe {
        NtWriteVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            out.as_mut_ptr().cast(),
            data.as_ptr().cast(),
            data.len(),
            &mut written,
        )
    };
    if status < 0 || written != data.len() {
        return Err(std::io::Error::from_raw_os_error(NO_ACCESS));
    }
    Ok(())
}

fn wait<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>, at_most: Duration) -> MutexGuard<'a, T> {
    condvar.wait_timeout(guard, at_most).unwrap_or_else(|e| e.into_inner()).0
}

/// Fills `out` from `offset` with `read`, until it is full, the file ends or
/// a read fails: the bytes there.
fn fill_from(read: &dyn Fn(&mut [u8], u64) -> std::io::Result<usize>, out: &mut [u8], offset: u64) -> usize {
    let mut done = 0;
    while done < out.len() {
        match read(&mut out[done..], offset + done as u64) {
            Ok(0) | Err(_) => break,
            Ok(n) => done += n,
        }
    }
    done
}

impl Cache {
    /// A cache of its own with its threads (leaked: they run for good).
    pub(super) fn start(settings: Settings) -> Option<&'static Cache> {
        let cache: &'static Cache = Box::leak(Box::new(Cache {
            settings,
            state: Mutex::new(State::default()),
            loaded: Condvar::new(),
            work: Condvar::new(),
            counts: Counts::default(),
            serials: AtomicU64::new(0),
        }));
        let started = (0..cache.settings.threads)
            .filter(|i| std::thread::Builder::new().name(format!("dstorage read cache {i}")).spawn(move || cache.serve()).is_ok())
            .count();
        if started == 0 {
            tracing::warn!("dstorage: no thread of the read cache started; files are read as before");
            return None;
        }
        Some(cache)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A file to read through the cache: `io` is a handle of the cache's
    /// own, opened for overlapped reads if `overlapped`.
    pub(super) fn source(&self, io: std::fs::File, overlapped: bool) -> Option<Arc<Source>> {
        let size = io.metadata().ok()?.len();
        let serial = self.serials.fetch_add(1, Ordering::Relaxed) + 1;
        Some(Arc::new(Source { serial, size, io, overlapped }))
    }

    /// The file's object is gone: its windows read go (those being read go
    /// to the oldest end once they are).
    pub(super) fn forget(&self, serial: u64) {
        let mut state = self.lock();
        let read: Vec<((u64, u64), u64, u64)> = state
            .windows
            .range((serial, 0)..=(serial, u64::MAX))
            .filter(|(_, w)| w.data.is_some())
            .map(|(&key, w)| (key, w.stamp, w.len))
            .collect();
        for (key, stamp, len) in read {
            state.windows.remove(&key);
            state.lru.remove(&stamp);
            state.bytes -= len;
        }
        state.streams.remove(&serial);
    }

    /// Plans the reads of a batch's file requests, in queue order, for the
    /// cache's threads; `class` is the queue's (0 low, 1 normal, 2 high).
    pub(super) fn plan(&self, wants: &[Want], class: usize) {
        let s = &self.settings;
        let w = s.window;
        let (gap, most, ahead) = (s.gap / w, (s.run / w).max(1), s.ahead.div_ceil(w));
        let mut state = self.lock();
        let mut chunks = Vec::new();
        let mut i = 0;
        while i < wants.len() {
            if state.planned >= s.cache / 2 {
                let rest: u64 = wants[i..].iter().map(|w| w.len).sum();
                self.counts.unplanned.fetch_add(rest, Ordering::Relaxed);
                break;
            }
            // One chunk: the windows its requests need, by file.
            let mut files: BTreeMap<u64, (Arc<Source>, Vec<u64>)> = BTreeMap::new();
            let mut taken = 0;
            while i < wants.len() && (taken == 0 || taken < s.chunk()) {
                let want = &wants[i];
                i += 1;
                if s.straight(want.len) || want.offset >= want.source.size {
                    continue;
                }
                taken += want.len;
                let end = (want.offset + want.len).min(want.source.size);
                let (_, windows) = files.entry(want.source.serial).or_insert_with(|| (want.source.clone(), Vec::new()));
                windows.extend(want.offset / w..=(end - 1) / w);
            }
            let mut loads = Vec::new();
            for (serial, (source, mut windows)) in files {
                windows.sort_unstable();
                windows.dedup();
                let last = (source.size - 1) / w;
                let new: Vec<u64> = windows
                    .into_iter()
                    .filter(|&x| state.claim((serial, x), s.window_len(source.size, x), false))
                    .collect();
                let mut streams = state.streams.get(&serial).copied().unwrap_or(([0; STREAMS], 0));
                for (first, mut count) in plan_runs(&new, gap, most) {
                    let mut owned = Vec::with_capacity(count as usize);
                    for x in first..first + count {
                        let between = new.binary_search(&x).is_err();
                        let mine = !between || state.claim((serial, x), s.window_len(source.size, x), true);
                        if between && mine {
                            self.counts.unasked_bytes.fetch_add(s.window_len(source.size, x), Ordering::Relaxed);
                        }
                        owned.push(mine);
                    }
                    // Goes on where a read of this file ended: read ahead.
                    let stream = streams.0.iter().position(|&end| end != 0 && first >= end && first <= end + gap);
                    if stream.is_some() {
                        let mut added = 0;
                        while added < ahead
                            && count < most
                            && first + count <= last
                            && state.claim((serial, first + count), s.window_len(source.size, first + count), true)
                        {
                            self.counts.unasked_bytes.fetch_add(s.window_len(source.size, first + count), Ordering::Relaxed);
                            owned.push(true);
                            count += 1;
                            added += 1;
                        }
                    }
                    let slot = stream.unwrap_or_else(|| {
                        let slot = streams.1 % STREAMS;
                        streams.1 += 1;
                        slot
                    });
                    streams.0[slot] = first + count;
                    let bytes: u64 = (first..first + count)
                        .zip(&owned)
                        .filter(|&(_, &mine)| mine)
                        .map(|(x, _)| s.window_len(source.size, x))
                        .sum();
                    state.planned += bytes;
                    loads.push(Load { source: source.clone(), first, owned });
                }
                state.streams.insert(serial, streams);
            }
            loads.sort_by_key(|l| (l.source.serial, l.first));
            if !loads.is_empty() {
                chunks.push(loads);
            }
        }
        let class = class.min(2);
        let any = !chunks.is_empty();
        state.chunks[class].extend(chunks);
        drop(state);
        if any {
            self.work.notify_all();
        }
    }

    /// A worker's read of `out.len()` bytes at `offset` of `source`: from
    /// its windows, which it reads itself if nobody has. `straight` reads the
    /// file as before (also what is read past the cache). As
    /// [`FileExt::seek_read`].
    pub(super) fn read(
        &self,
        source: &Source,
        out: &mut [u8],
        offset: u64,
        straight: &dyn Fn(&mut [u8], u64) -> std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        let s = &self.settings;
        let c = &self.counts;
        c.requests.fetch_add(1, Ordering::Relaxed);
        c.request_bytes.fetch_add(out.len() as u64, Ordering::Relaxed);
        if s.straight(out.len() as u64) || offset >= source.size {
            c.straight.fetch_add(1, Ordering::Relaxed);
            return straight(out, offset);
        }
        let w = s.window;
        let serial = source.serial;
        let end = (offset + out.len() as u64).min(source.size);
        let (first, last) = (offset / w, (end - 1) / w);
        // Ours to read: those nobody has.
        let mut mine = Vec::new();
        let mut hit = true;
        {
            let mut state = self.lock();
            for x in first..=last {
                match state.windows.get(&(serial, x)) {
                    Some(window) => hit &= window.data.is_some(),
                    None => {
                        state.claim((serial, x), s.window_len(source.size, x), false);
                        mine.push(x);
                        hit = false;
                    }
                }
            }
        }
        // Every window's bytes: ours as we read them (the cache may let them
        // go at once), the others as they are read.
        let mut got: Vec<Option<Arc<[u8]>>> = vec![None; (last - first + 1) as usize];
        let mut missing = false;
        for (from, count) in plan_runs(&mine, 0, u64::MAX) {
            let at = from * w;
            let mut buffer = vec![0; ((from + count) * w).min(source.size).saturating_sub(at) as usize];
            let n = fill_from(straight, &mut buffer, at);
            c.disk_reads.fetch_add(1, Ordering::Relaxed);
            c.disk_bytes.fetch_add(n as u64, Ordering::Relaxed);
            for x in from..from + count {
                let (start, len) = (((x - from) * w) as usize, s.window_len(source.size, x) as usize);
                if n >= start + len {
                    got[(x - first) as usize] = Some(Arc::from(&buffer[start..start + len]));
                } else {
                    missing = true;
                }
            }
            self.finish(source, from, &vec![true; count as usize], &buffer[..n], false);
        }
        let waited = Instant::now();
        let mut state = self.lock();
        while !missing {
            let mut waiting = false;
            for (k, slot) in got.iter_mut().enumerate().filter(|(_, slot)| slot.is_none()) {
                let key = (serial, first + k as u64);
                match state.windows.get(&key).map(|window| window.data.is_some()) {
                    Some(true) => {
                        let (data, unasked) = state.take(key).expect("a window read");
                        c.unasked_used.fetch_add(unasked, Ordering::Relaxed);
                        *slot = Some(data);
                    }
                    Some(false) => waiting = true,
                    None => missing = true,
                }
            }
            if missing || !waiting {
                break;
            }
            if waited.elapsed() > LONGEST_WAIT {
                tracing::warn!(offset, len = out.len(), "dstorage read cache: a window was not read in 10 s; the request is read straight");
                missing = true;
                break;
            }
            state = wait(&self.loaded, state, Duration::from_millis(500));
        }
        drop(state);
        c.waited_ns.fetch_add(waited.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if missing {
            c.fallbacks.fetch_add(1, Ordering::Relaxed);
            return straight(out, offset);
        }
        if hit {
            c.hits.fetch_add(1, Ordering::Relaxed);
        }
        let mut bytes = Vec::with_capacity((end - offset) as usize);
        for (k, data) in got.iter().enumerate() {
            let data = data.as_deref().expect("every window read");
            let start = (first + k as u64) * w;
            let from = offset.max(start);
            let to = end.min(start + data.len() as u64);
            if from < to {
                bytes.extend_from_slice(&data[(from - start) as usize..(to - start) as usize]);
            }
        }
        kernel_copy(&mut out[..bytes.len()], &bytes)?;
        Ok(bytes.len())
    }

    /// The windows `first..` of `source` marked in `owned` were read as
    /// `data` (from the first one's start; short if the read was).
    fn finish(&self, source: &Source, first: u64, owned: &[bool], data: &[u8], planned: bool) {
        let s = &self.settings;
        let filled: Vec<Option<Arc<[u8]>>> = owned
            .iter()
            .enumerate()
            .map(|(k, &mine)| {
                let x = first + k as u64;
                let (at, len) = ((k as u64 * s.window) as usize, s.window_len(source.size, x) as usize);
                (mine && data.len() >= at + len).then(|| Arc::from(&data[at..at + len]))
            })
            .collect();
        let mut state = self.lock();
        for (k, (&mine, data)) in owned.iter().zip(filled).enumerate() {
            if !mine {
                continue;
            }
            let key = (source.serial, first + k as u64);
            if planned {
                state.planned = state.planned.saturating_sub(s.window_len(source.size, key.1));
            }
            match data {
                Some(data) => state.fill(key, data),
                None => state.fail(key),
            }
        }
        let evicted = state.evict(s.cache);
        drop(state);
        self.counts.evicted.fetch_add(evicted, Ordering::Relaxed);
        self.loaded.notify_all();
    }

    /// A cache thread: reads the next chunk, highest class first.
    fn serve(&self) {
        loop {
            let chunk = {
                let mut state = self.lock();
                loop {
                    if let Some(chunk) = state.chunks.iter_mut().rev().find_map(VecDeque::pop_front) {
                        break chunk;
                    }
                    state = self.work.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            };
            let mut flying: VecDeque<Flying> = VecDeque::new();
            for load in chunk {
                if flying.len() >= self.settings.in_flight
                    && let Some(oldest) = flying.pop_front()
                {
                    self.land(oldest);
                }
                if let Some(read) = self.begin(load) {
                    flying.push_back(read);
                }
            }
            while let Some(oldest) = flying.pop_front() {
                self.land(oldest);
            }
        }
    }

    /// The file bytes `load` covers.
    fn span(&self, load: &Load) -> (u64, usize) {
        let at = load.first * self.settings.window;
        let end = ((load.first + load.owned.len() as u64) * self.settings.window).min(load.source.size);
        (at, end.saturating_sub(at) as usize)
    }

    /// Starts `load`'s read; `None` if it is done already (read at once, or
    /// failed).
    fn begin(&self, load: Load) -> Option<Flying> {
        let (at, len) = self.span(&load);
        let mut buffer = vec![0u8; len];
        if !load.source.overlapped {
            let io = &load.source.io;
            let n = fill_from(&|out: &mut [u8], offset: u64| io.seek_read(out, offset), &mut buffer, at);
            self.landed(load, &buffer[..n]);
            return None;
        }
        let Some(event) = Event::new() else {
            self.landed(load, &[]);
            return None;
        };
        let mut overlapped = Box::new(Overlapped::new(at, event.0));
        // SAFETY: the buffer and the OVERLAPPED stay where they are (heap)
        // until the read is waited for (`land`, or `Flying`'s drop).
        let started = unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                load.source.io.as_raw_handle(),
                buffer.as_mut_ptr(),
                len as u32,
                std::ptr::null_mut(),
                &mut overlapped.0,
            )
        } != 0;
        if !started && std::io::Error::last_os_error().raw_os_error() != Some(windows_sys::Win32::Foundation::ERROR_IO_PENDING as i32) {
            self.landed(load, &[]);
            return None;
        }
        Some(Flying { load: Some(load), buffer, overlapped, _event: event, waited: false })
    }

    /// Waits for a read begun and hands on its bytes.
    fn land(&self, mut read: Flying) {
        let n = read.wait();
        let load = read.load.take().expect("a read's load");
        self.landed(load, &read.buffer[..n]);
    }

    fn landed(&self, load: Load, data: &[u8]) {
        self.counts.disk_reads.fetch_add(1, Ordering::Relaxed);
        self.counts.disk_bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
        self.finish(&load.source, load.first, &load.owned, data, true);
    }

    /// The line of the last `elapsed`, and its counts start again.
    pub(super) fn report(&self, elapsed: Duration) {
        let c = &self.counts;
        let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
        let mib = |b: u64| b as f64 / f64::from(1 << 20);
        let (requests, request_bytes) = (take(&c.requests), take(&c.request_bytes));
        let (reads, read_bytes) = (take(&c.disk_reads), take(&c.disk_bytes));
        let cached = self.lock().bytes;
        let seconds = elapsed.as_secs_f64().max(1e-3);
        tracing::info!(
            requests,
            requested_mib = format_args!("{:.1}", mib(request_bytes)),
            all_cached = take(&c.hits),
            straight = take(&c.straight),
            straight_after_a_failed_window = take(&c.fallbacks),
            disk_reads = reads,
            disk_mib = format_args!("{:.1}", mib(read_bytes)),
            disk_mib_per_s = format_args!("{:.1}", mib(read_bytes) / seconds),
            kib_a_read = format_args!("{:.0}", read_bytes as f64 / 1024.0 / reads.max(1) as f64),
            ahead_or_between_mib = format_args!("{:.1}", mib(take(&c.unasked_bytes))),
            of_it_used_mib = format_args!("{:.1}", mib(take(&c.unasked_used))),
            evicted_mib = format_args!("{:.1}", mib(take(&c.evicted))),
            not_planned_mib = format_args!("{:.1}", mib(take(&c.unplanned))),
            workers_waiting = format_args!("{:.2}", take(&c.waited_ns) as f64 / 1e9 / seconds),
            cached_mib = format_args!("{:.1}", mib(cached)),
            "dstorage read cache: last {seconds:.1} s"
        );
    }
}

/// An OVERLAPPED for a read at `offset`, set by `event` when done.
struct Overlapped(windows_sys::Win32::System::IO::OVERLAPPED);

impl Overlapped {
    fn new(offset: u64, event: windows_sys::Win32::Foundation::HANDLE) -> Overlapped {
        let mut o = windows_sys::Win32::System::IO::OVERLAPPED { hEvent: event, ..Default::default() };
        o.Anonymous.Anonymous.Offset = offset as u32;
        o.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        Overlapped(o)
    }
}

/// A manual-reset event, closed when dropped.
struct Event(windows_sys::Win32::Foundation::HANDLE);

impl Event {
    fn new() -> Option<Event> {
        // SAFETY: a plain unnamed event.
        let event = unsafe { windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        (!event.is_null()).then_some(Event(event))
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: our own event.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// A read begun on an overlapped handle. Its buffer and OVERLAPPED stay
/// until the read is over: waited for, or cancelled and waited for when
/// dropped first.
struct Flying {
    load: Option<Load>,
    buffer: Vec<u8>,
    overlapped: Box<Overlapped>,
    _event: Event,
    waited: bool,
}

impl Flying {
    fn handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.load.as_ref().map_or(std::ptr::null_mut(), |l| l.source.io.as_raw_handle())
    }

    /// Waits for the read: the bytes read (0 if it failed).
    fn wait(&mut self) -> usize {
        let mut n = 0;
        // SAFETY: the read was begun on this handle with this OVERLAPPED.
        let done = unsafe { windows_sys::Win32::System::IO::GetOverlappedResult(self.handle(), &self.overlapped.0, &mut n, 1) } != 0;
        self.waited = true;
        if done { (n as usize).min(self.buffer.len()) } else { 0 }
    }
}

impl Drop for Flying {
    fn drop(&mut self) {
        if !self.waited && self.load.is_some() {
            // SAFETY: as in `wait`; cancelled first so the wait is short.
            unsafe { windows_sys::Win32::System::IO::CancelIoEx(self.handle(), &self.overlapped.0) };
            self.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(cache_mib: u64) -> Settings {
        Settings { cache: cache_mib << 20, window: 64 << 10, gap: 256 << 10, run: 8 << 20, ahead: 1 << 20, in_flight: 8, threads: 2 }
    }

    #[test]
    fn switches_parse() {
        let none = |_: &str| None;
        assert_eq!(Settings::parse(none), None, "off unless set");
        let set = |pairs: &'static [(&'static str, &'static str)]| move |name: &str| pairs.iter().find(|p| p.0 == name).map(|p| p.1.to_string());
        assert_eq!(Settings::parse(set(&[("VICTORY_READ_CACHE_MIB", "0")])), None);
        assert_eq!(Settings::parse(set(&[("VICTORY_READ_CACHE_MIB", "512")])), Some(settings(512)));
        let odd = Settings::parse(set(&[
            ("VICTORY_READ_CACHE_MIB", "99999"),
            ("VICTORY_READ_WINDOW_KIB", "6"),
            ("VICTORY_READ_RUN_KIB", "1"),
            ("VICTORY_READ_IN_FLIGHT", "0"),
            ("VICTORY_READ_AHEAD_KIB", "x"),
        ]))
        .unwrap();
        assert_eq!((odd.cache, odd.window, odd.run, odd.in_flight, odd.ahead), (16_384 << 20, 4096, 4096, 1, 1 << 20));
    }

    #[test]
    fn runs_join_near_windows_up_to_the_most() {
        assert_eq!(plan_runs(&[], 4, 128), Vec::<(u64, u64)>::new());
        assert_eq!(plan_runs(&[7], 4, 128), [(7, 1)]);
        // 0 and 3 are 2 apart, 3 and 9 are 5 apart.
        assert_eq!(plan_runs(&[0, 3, 9, 10], 4, 128), [(0, 4), (9, 2)]);
        assert_eq!(plan_runs(&[0, 3, 9, 10], 5, 128), [(0, 11)]);
        // At most 4 windows a run.
        assert_eq!(plan_runs(&[0, 1, 2, 3, 4, 5], 0, 4), [(0, 4), (4, 2)]);
        assert_eq!(plan_runs(&[0, 1, 2], 0, 0), [(0, 1), (1, 1), (2, 1)]);
        assert_eq!(plan_runs(&[5, u64::MAX - 1], 0, u64::MAX), [(5, 1), (u64::MAX - 1, 1)]);
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 13 + i / 4093) as u8).collect()
    }

    /// A file of `len` bytes, a cache of `mib` and the file's source in it
    /// (overlapped or not), and a straight reader of the file.
    fn setup(len: usize, mib: u64, overlapped: bool) -> (tempfile::TempDir, Vec<u8>, &'static Cache, Arc<Source>, std::fs::File) {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        let plain = pattern(len);
        std::fs::write(&path, &plain).unwrap();
        let cache = Cache::start(settings(mib)).unwrap();
        let flags = if overlapped { windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED } else { 0 };
        let io = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(&path).unwrap();
        let source = cache.source(io, overlapped).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        (dir, plain, cache, source, file)
    }

    fn read_all(cache: &Cache, source: &Source, file: &std::fs::File, at: u64, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut done = 0;
        while done < len {
            let n = cache.read(source, &mut out[done..], at + done as u64, &|o: &mut [u8], off: u64| file.seek_read(o, off)).unwrap();
            if n == 0 {
                break;
            }
            done += n;
        }
        out.truncate(done);
        out
    }

    /// Requests planned as a batch, and not, give the file's bytes; past
    /// the end they end where the file does.
    #[test]
    fn reads_give_the_files_bytes() {
        for overlapped in [true, false] {
            let len = 3 * (1 << 20) + 12_345;
            let (_dir, plain, cache, source, file) = setup(len, 64, overlapped);
            let requests: Vec<(u64, usize)> = (0..400u64)
                .map(|i| ((i * 7919 * 4099) % len as u64, 1 + ((i * 104_729) % (60 << 10)) as usize))
                .chain([(0, 1), (65_535, 2), (len as u64 - 10, 10), (len as u64 - 10, 100), (1 << 20, 5 << 20)])
                .collect();
            let wants: Vec<Want> = requests[..200].iter().map(|&(at, n)| Want { source: source.clone(), offset: at, len: n as u64 }).collect();
            cache.plan(&wants, 1);
            for &(at, n) in &requests {
                let got = read_all(cache, &source, &file, at, n);
                let end = (at as usize + n).min(len);
                assert!(got == plain[at as usize..end], "{overlapped} {at} {n}");
            }
            // A batch whose windows are all read: no reads of the disk.
            cache.plan(&wants, 2);
            let before = cache.counts.disk_reads.load(Ordering::Relaxed);
            for want in &wants {
                read_all(cache, &source, &file, want.offset, want.len as usize);
            }
            assert_eq!(cache.counts.disk_reads.load(Ordering::Relaxed), before);
            cache.forget(source.serial);
            assert_eq!(cache.lock().windows.range((source.serial, 0)..=(source.serial, u64::MAX)).count(), 0);
        }
    }

    /// Requests near each other in a batch are read in few reads, in file
    /// order, the windows between them too.
    #[test]
    fn a_batch_is_read_in_few_reads() {
        let (_dir, plain, cache, source, file) = setup(12 << 20, 64, true);
        // 100 requests of 20 KiB, 100 KiB apart, in a jumbled order.
        let mut offsets: Vec<u64> = (0..100u64).map(|i| i * 100 << 10).collect();
        offsets.sort_by_key(|&o| (o * 2_654_435_761) % 1013);
        let wants: Vec<Want> = offsets.iter().map(|&at| Want { source: source.clone(), offset: at, len: 20 << 10 }).collect();
        cache.plan(&wants, 0);
        for want in &wants {
            let got = read_all(cache, &source, &file, want.offset, want.len as usize);
            assert!(got == plain[want.offset as usize..(want.offset + want.len) as usize]);
        }
        // 10 MB in reads of at most 8 MiB: 2; the workers read none.
        assert_eq!(cache.counts.disk_reads.load(Ordering::Relaxed), 2);
        assert_eq!(cache.counts.fallbacks.load(Ordering::Relaxed), 0);
    }

    /// The cache holds at most its size, but for windows being read.
    #[test]
    fn the_cache_stays_within_its_size() {
        let (_dir, plain, cache, source, file) = setup(8 << 20, 1, false);
        for i in 0..200u64 {
            let at = (i * 37 << 10) % (8 << 20);
            let got = read_all(cache, &source, &file, at, 30_000);
            let end = (at as usize + 30_000).min(plain.len());
            assert!(got == plain[at as usize..end]);
            assert!(cache.lock().bytes <= 1 << 20);
        }
        assert!(cache.counts.evicted.load(Ordering::Relaxed) > 0);
    }

    /// A destination that is not writable fails the read, as a read straight
    /// into it does, and is not faulted on.
    #[test]
    fn a_destination_not_writable_fails_the_read() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect};
        let (_dir, plain, cache, source, file) = setup(1 << 20, 64, false);
        // SAFETY: a fresh page of our own.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        assert!(!at.is_null());
        let mut old = 0;
        // SAFETY: our page, read-only now; written only through the kernel.
        unsafe { VirtualProtect(at.cast(), 4096, PAGE_READONLY, &mut old) };
        let out = unsafe { std::slice::from_raw_parts_mut(at, 4096) };
        let read = |out: &mut [u8]| cache.read(&source, out, 70_000, &|o: &mut [u8], off: u64| file.seek_read(o, off));
        assert_eq!(read(out).unwrap_err().raw_os_error(), Some(998));
        // SAFETY: as above.
        unsafe { VirtualProtect(at.cast(), 4096, PAGE_READWRITE, &mut old) };
        assert_eq!(read(out).unwrap(), 4096);
        assert!(out[..] == plain[70_000..74_096]);
        // SAFETY: our page; `out` is not used again.
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
    }

    /// A window that cannot be read sends its request straight, which
    /// gives what the file gives.
    #[test]
    fn a_failed_window_reads_straight() {
        let (_dir, _plain, cache, source, _file) = setup(1 << 20, 64, false);
        let fails = |_: &mut [u8], _: u64| -> std::io::Result<usize> { Err(std::io::Error::from_raw_os_error(5)) };
        let mut out = [0u8; 100];
        let error = cache.read(&source, &mut out, 1000, &fails).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert_eq!(cache.counts.fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(cache.lock().bytes, 0, "nothing kept of it");
    }
}
