//! System and process memory figures, used to size the 3D map's caches.
//!
//! Budgets scale with the installed RAM so the streamer behaves on a 16 GB
//! laptop as well as a 64 GB workstation. On targets other than Windows and
//! macOS the figures fall back to a conservative 16 GB machine.

#[derive(Clone, Copy, Debug)]
pub struct MemInfo {
    /// Installed physical RAM (bytes).
    pub total: u64,
    /// Physical RAM currently available to programs (bytes).
    pub avail: u64,
    /// This process's committed private memory (bytes).
    pub process: u64,
}

#[cfg(windows)]
pub fn query() -> MemInfo {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut ms: MEMORYSTATUSEX = std::mem::zeroed();
        ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        let ok = GlobalMemoryStatusEx(&mut ms) != 0;
        let mut pc: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        pc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ok2 =
            GetProcessMemoryInfo(GetCurrentProcess(), &mut pc as *mut _ as *mut _, pc.cb) != 0;
        MemInfo {
            total: if ok { ms.ullTotalPhys } else { 16 << 30 },
            avail: if ok { ms.ullAvailPhys } else { 8 << 30 },
            process: if ok2 { pc.PrivateUsage as u64 } else { 0 },
        }
    }
}

#[cfg(target_os = "macos")]
pub fn query() -> MemInfo {
    fn sysctl<T: Copy + Default>(name: &std::ffi::CStr) -> Option<T> {
        let mut v = T::default();
        let mut len = std::mem::size_of::<T>();
        let r = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                &mut v as *mut T as *mut _,
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (r == 0 && len == std::mem::size_of::<T>()).then_some(v)
    }
    let total = sysctl::<u64>(c"hw.memsize").unwrap_or(16 << 30);
    // percentage of RAM the kernel considers available (free + reclaimable)
    let avail = sysctl::<u32>(c"kern.memorystatus_level")
        .map_or(8 << 30, |pct| total / 100 * pct.min(100) as u64);
    // physical footprint: what Activity Monitor shows as "Memory"
    let process = unsafe {
        let mut ri: libc::rusage_info_v2 = std::mem::zeroed();
        let ok = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            &mut ri as *mut _ as *mut _,
        ) == 0;
        if ok {
            ri.ri_phys_footprint
        } else {
            0
        }
    };
    MemInfo {
        total,
        avail,
        process,
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn query() -> MemInfo {
    MemInfo {
        total: 16 << 30,
        avail: 8 << 30,
        process: 0,
    }
}

/// Memory limits for the 3D map, derived from installed RAM and dedicated GPU
/// VRAM (when available).
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// Above this the streamer stops loading, shrinks new textures and evicts
    /// everything that is not on screen.
    pub soft: u64,
    /// Above this it also drops visible models, farthest first.
    pub hard: u64,
    /// Estimated texture bytes before new loads fall back to 64 px.
    pub textures: u64,
    /// Maximum number of resident models.
    pub models: usize,
    /// Keep at least this much RAM free for the rest of the system.
    pub keep_free: u64,
    /// Proactive dedicated-VRAM soft cap derived from the GPU adapter (bytes),
    /// if detected; avoids spilling into slow shared system memory.
    pub vram_soft: Option<u64>,
}

impl Budget {
    pub fn for_total(total: u64) -> Budget {
        Self::for_system(total, gpu_vram_total())
    }

    pub fn for_system(total: u64, vram_total: Option<u64>) -> Budget {
        const GB: u64 = 1 << 30;
        let total = total.max(4 * GB);
        let gb = total / GB;
        // Keep system RAM lean even on 64 GB workstations: the streamer should
        // park assets in dedicated GPU VRAM instead of hoarding 10+ GB of RAM.
        let soft = ((total as f64 * 0.14) as u64).clamp(2 * GB, 6 * GB);
        let hard = ((soft as f64 * 1.45) as u64).min((total as f64 * 0.25) as u64);
        let textures = match vram_total {
            Some(vram) => ((vram as f64 * 0.40) as u64).clamp(GB / 2, 8 * GB),
            None => (total / 16).clamp(GB / 2, 3 * GB),
        };
        let vram_soft = vram_total.map(|v| ((v as f64 * 0.75) as u64).max(GB));
        Budget {
            soft,
            hard,
            textures,
            models: (gb as usize * 100).clamp(800, 3200),
            keep_free: (total / 8).clamp(GB, 4 * GB),
            vram_soft,
        }
    }

    /// Maximum GPU bytes kept for loaded map cells before LRU eviction.
    pub fn cell_gpu_cap(&self) -> u64 {
        const MB: u64 = 1 << 20;
        match self.vram_soft {
            Some(v) => ((v as f64 * 0.22) as u64).clamp(512 * MB, 2560 * MB),
            None => 1536 * MB,
        }
    }

    /// 0 = fine, 1 = over the soft cap (or the system is low on RAM), 2 = over the hard cap.
    pub fn pressure(&self, m: &MemInfo) -> u8 {
        if m.process > self.hard || m.avail < self.keep_free / 2 {
            2
        } else if m.process > self.soft || m.avail < self.keep_free {
            1
        } else {
            0
        }
    }
}

/// Dedicated video memory of the primary hardware GPU adapter (bytes), cached
/// after the first query. On macOS unified memory returns ~65% of physical RAM.
pub fn gpu_vram_total() -> Option<u64> {
    static VRAM: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *VRAM.get_or_init(query_gpu_vram_total)
}

#[cfg(windows)]
fn query_gpu_vram_total() -> Option<u64> {
    use std::ffi::c_void;
    type HModule = *mut c_void;
    type FarProc = *const c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> HModule;
        fn GetProcAddress(module: HModule, name: *const u8) -> FarProc;
        fn FreeLibrary(module: HModule) -> i32;
    }
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }
    // IID_IDXGIFactory1 = {770aae78-f26f-4dba-a829-253c83d1b387}
    const IID_IDXGIFACTORY1: Guid = Guid {
        data1: 0x770a_ae78,
        data2: 0xf26f,
        data3: 0x4dba,
        data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };
    #[repr(C)]
    struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: [u32; 2],
        flags: u32,
    }
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
    const DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002_u32 as i32;

    type CreateDxgiFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
    type EnumAdapters1Fn =
        unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;

    unsafe {
        let name: Vec<u16> = "dxgi.dll\0".encode_utf16().collect();
        let lib = LoadLibraryW(name.as_ptr());
        if lib.is_null() {
            return None;
        }
        let proc = GetProcAddress(lib, b"CreateDXGIFactory1\0".as_ptr());
        if proc.is_null() {
            FreeLibrary(lib);
            return None;
        }
        let create: CreateDxgiFactory1Fn = std::mem::transmute(proc);
        let mut factory: *mut c_void = std::ptr::null_mut();
        if create(&IID_IDXGIFACTORY1, &mut factory) < 0 || factory.is_null() {
            FreeLibrary(lib);
            return None;
        }
        let f_vtbl = *(factory as *const *const *const c_void);
        let enum_adapters1: EnumAdapters1Fn = std::mem::transmute(*f_vtbl.add(12));
        let f_release: ReleaseFn = std::mem::transmute(*f_vtbl.add(2));

        let mut best: u64 = 0;
        let mut idx = 0u32;
        loop {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            let hr = enum_adapters1(factory, idx, &mut adapter);
            if hr == DXGI_ERROR_NOT_FOUND || hr < 0 || adapter.is_null() {
                break;
            }
            let a_vtbl = *(adapter as *const *const *const c_void);
            let get_desc1: GetDesc1Fn = std::mem::transmute(*a_vtbl.add(10));
            let a_release: ReleaseFn = std::mem::transmute(*a_vtbl.add(2));
            let mut desc: DxgiAdapterDesc1 = std::mem::zeroed();
            if get_desc1(adapter, &mut desc) >= 0 && (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) == 0
            {
                best = best.max(desc.dedicated_video_memory as u64);
            }
            a_release(adapter);
            idx += 1;
        }
        f_release(factory);
        FreeLibrary(lib);
        (best >= 256 << 20).then_some(best)
    }
}

#[cfg(target_os = "macos")]
fn query_gpu_vram_total() -> Option<u64> {
    Some((query().total as f64 * 0.65) as u64)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn query_gpu_vram_total() -> Option<u64> {
    None
}

/// This process's GPU memory as the OS reports it (bytes): dedicated video
/// memory and shared (system) memory. Shared use that grows means the card
/// is full and allocations spill into RAM, which is slow to draw from.
/// Sampled about once a second on a background thread (the counters are
/// slow to read); None until the first sample, or where unsupported.
pub fn gpu_process() -> Option<(u64, u64)> {
    use std::sync::atomic::Ordering::Relaxed;
    gpu_sampler_start();
    let (d, s) = (GPU_DED.load(Relaxed), GPU_SHARED.load(Relaxed));
    (d != u64::MAX).then_some((d, s))
}

static GPU_DED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
static GPU_SHARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
fn gpu_sampler_start() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        std::thread::spawn(|| {
            use std::sync::atomic::Ordering::Relaxed;
            use windows_sys::Win32::System::Performance::*;
            let wide = |s: &str| {
                s.encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>()
            };
            let pid = std::process::id();
            unsafe {
                let mut q: isize = 0;
                if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 {
                    return;
                }
                // one instance per adapter / memory segment group: sum them
                let mut cs = [0isize; 2];
                for (k, what) in ["Dedicated Usage", "Shared Usage"].iter().enumerate() {
                    let path = wide(&format!("\\GPU Process Memory(pid_{pid}_*)\\{what}"));
                    if PdhAddEnglishCounterW(q, path.as_ptr(), 0, &mut cs[k]) != 0 {
                        return;
                    }
                }
                let sum = |c: isize| -> Option<u64> {
                    let (mut size, mut n) = (0u32, 0u32);
                    let r = PdhGetFormattedCounterArrayW(
                        c,
                        PDH_FMT_LARGE,
                        &mut size,
                        &mut n,
                        std::ptr::null_mut(),
                    );
                    if r != PDH_MORE_DATA || size == 0 {
                        return None;
                    }
                    // the buffer also holds the instance names: allocate it as u64s for alignment
                    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
                    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                    if PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut n, items) != 0
                    {
                        return None;
                    }
                    Some(
                        (0..n as usize)
                            .map(|i| (*items.add(i)).FmtValue.Anonymous.largeValue.max(0) as u64)
                            .sum(),
                    )
                };
                loop {
                    if PdhCollectQueryData(q) == 0 {
                        if let (Some(d), Some(s)) = (sum(cs[0]), sum(cs[1])) {
                            GPU_SHARED.store(s, Relaxed);
                            GPU_DED.store(d, Relaxed);
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                }
            }
        });
    });
}

#[cfg(not(windows))]
fn gpu_sampler_start() {}

/// Run the calling (worker) thread below normal priority, so loading never
/// starves the UI thread.
pub fn lower_thread_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

pub fn gb(b: u64) -> f32 {
    b as f32 / (1u64 << 30) as f32
}

impl Budget {
    /// A user-chosen cap (GB) instead of the RAM-derived one; textures and
    /// model counts scale with it.
    pub fn with_cap(mut self, cap_gb: f32) -> Budget {
        let cap = (cap_gb.max(1.0) as f64 * (1u64 << 30) as f64) as u64;
        self.soft = cap;
        self.hard = (cap as f64 * 1.3) as u64;
        self.textures = self.textures.min(cap / 3);
        self.models = self.models.min((cap_gb.max(1.0) * 900.0) as usize);
        self
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn budget_decouples_ram_from_vram() {
        const GB: u64 = 1 << 30;
        let b = Budget::for_system(64 * GB, Some(16 * GB));
        assert_eq!(b.soft, 6 * GB);
        assert!(b.textures >= 6 * GB && b.textures <= 8 * GB);
        assert_eq!(b.vram_soft, Some(12 * GB));
        assert!(b.models <= 3200);
        assert!(b.cell_gpu_cap() >= 1536 << 20);
    }

    #[cfg(windows)]
    #[test]
    fn dxgi_reports_real_vram_on_windows() {
        let v = gpu_vram_total();
        if let Some(bytes) = v {
            assert!(bytes >= 256 << 20, "unexpected VRAM {bytes}");
            eprintln!("DXGI dedicated VRAM: {:.2} GB", gb(bytes));
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn macos_figures_are_real() {
        let m = super::query();
        assert!(
            m.total >= 4 << 30 && m.total % (1 << 20) == 0,
            "total {}",
            m.total
        );
        assert!(m.avail > 0 && m.avail <= m.total, "avail {}", m.avail);
        assert!(
            m.process > 1 << 20 && m.process < m.total,
            "process {}",
            m.process
        );
        eprintln!(
            "total {} GB, avail {} GB, process {} MB",
            m.total >> 30,
            m.avail >> 30,
            m.process >> 20
        );
    }
}
