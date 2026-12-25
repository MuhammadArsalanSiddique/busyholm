use std::sync::atomic::{AtomicU64, Ordering};
use std::{sync::OnceLock, time::{Instant, SystemTime, UNIX_EPOCH}};

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
    /// Elapsed monotonic time, independent of wall-clock adjustments.
    fn monotonic_ms(&self) -> u64 { self.now_ms() }
}

#[derive(Default)]
pub struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
    }
    fn monotonic_ms(&self) -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
}

pub struct FakeClock { wall: AtomicU64, monotonic: AtomicU64 }
impl FakeClock {
    pub fn new(now: u64) -> Self { Self { wall: AtomicU64::new(now), monotonic: AtomicU64::new(0) } }
    pub fn set(&self, now: u64) {
        let old=self.wall.swap(now, Ordering::SeqCst);
        self.monotonic.fetch_add(now.saturating_sub(old), Ordering::SeqCst);
    }
    pub fn set_wall(&self, now: u64) { self.wall.store(now, Ordering::SeqCst); }
    pub fn advance(&self, ms: u64) { self.wall.fetch_add(ms, Ordering::SeqCst); self.monotonic.fetch_add(ms, Ordering::SeqCst); }
}
impl Clock for FakeClock {
    fn now_ms(&self) -> u64 { self.wall.load(Ordering::SeqCst) }
    fn monotonic_ms(&self) -> u64 { self.monotonic.load(Ordering::SeqCst) }
}

/// When this computer started (wall clock ms). `None` where that is not known.
pub fn booted_at()->Option<u64> {
    #[cfg(target_os="macos")] {
        let mut at=libc::timeval{tv_sec:0,tv_usec:0};let mut len=std::mem::size_of::<libc::timeval>();
        // SAFETY: the name is a C string; `at` is as long as `len` says.
        let ok=unsafe {libc::sysctlbyname(c"kern.boottime".as_ptr(),(&mut at as *mut libc::timeval).cast(),&mut len,std::ptr::null_mut(),0)}==0;
        (ok&&at.tv_sec>0).then(||at.tv_sec as u64*1000)
    }
    #[cfg(target_os="linux")] {
        std::fs::read_to_string("/proc/stat").ok()?.lines().find_map(|l|l.strip_prefix("btime ")).and_then(|s|s.trim().parse::<u64>().ok()).map(|s|s*1000)
    }
    #[cfg(not(any(target_os="macos",target_os="linux")))] {None}
}
