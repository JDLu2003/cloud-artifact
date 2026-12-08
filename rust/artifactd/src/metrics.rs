//! 运行指标：最近 60 分钟每分钟的请求数、错误数、延迟和进程资源，以及主机资源快照。

use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SLOTS: i64 = 60;
const BOUNDS: [f64; 10] = [5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, f64::INFINITY];

#[derive(Serialize, Default, Clone, Copy)]
struct Minute {
    minute: i64,
    requests: i64,
    errors: i64,
    client: i64,
    #[serde(skip)]
    lat_sum: f64,
    #[serde(skip)]
    buckets: [i64; 10],
    p95_ms: f64,
    avg_ms: f64,
    cpu: f64,
    rss: i64,
}

struct State {
    ring: [Minute; SLOTS as usize],
    last_cpu: (f64, Instant),
    cpu_now: f64,
}

pub struct Metrics {
    started: Instant,
    s: Mutex<State>,
}

fn slot(ring: &mut [Minute; SLOTS as usize]) -> &mut Minute {
    let m = crate::now() / 60;
    let s = &mut ring[(m % SLOTS) as usize];
    if s.minute != m {
        *s = Minute { minute: m, ..Default::default() };
    }
    s
}

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn read_int(p: &str) -> i64 {
    read(p).trim().parse().unwrap_or(0)
}

fn page_size() -> i64 {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as i64 }
}

fn proc_rss() -> i64 {
    read("/proc/self/statm").split_whitespace().nth(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0) * page_size()
}

fn proc_cpu_secs() -> f64 {
    let stat = read("/proc/self/stat");
    let f: Vec<&str> = stat.rsplit_once(')').map(|x| x.1).unwrap_or("").split_whitespace().collect();
    let ticks: f64 = f.get(11).and_then(|s| s.parse().ok()).unwrap_or(0.0) + f.get(12).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    ticks / unsafe { libc::sysconf(libc::_SC_CLK_TCK) as f64 }
}

fn meminfo(key: &str) -> i64 {
    read("/proc/meminfo")
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse::<i64>().ok())
        .unwrap_or(0)
        << 10
}

/// 目录所在文件系统的 (总字节, 可用字节)。
pub fn disk(dir: &std::path::Path) -> (i64, i64) {
    let Ok(p) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else { return (0, 0) };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(p.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    ((st.f_blocks * st.f_frsize) as i64, (st.f_bavail * st.f_frsize) as i64)
}

impl Metrics {
    pub fn new() -> Metrics {
        Metrics {
            started: Instant::now(),
            s: Mutex::new(State { ring: [Minute::default(); SLOTS as usize], last_cpu: (proc_cpu_secs(), Instant::now()), cpu_now: 0.0 }),
        }
    }

    pub fn observe(&self, status: u16, d: Duration) {
        let ms = d.as_secs_f64() * 1000.0;
        let mut st = self.s.lock().unwrap();
        let s = slot(&mut st.ring);
        s.requests += 1;
        match status {
            500.. => s.errors += 1,
            400.. => s.client += 1,
            _ => {}
        }
        s.lat_sum += ms;
        s.buckets[BOUNDS.iter().position(|b| ms <= *b).unwrap()] += 1;
    }

    /// 每 10 秒采样一次进程 CPU 和内存。
    pub fn sample(&self) {
        let (cpu, now) = (proc_cpu_secs(), Instant::now());
        let rss = proc_rss();
        let mut st = self.s.lock().unwrap();
        let (last, at) = st.last_cpu;
        let el = now.duration_since(at).as_secs_f64();
        st.cpu_now = if el > 0.0 { (cpu - last) / el * 100.0 } else { 0.0 };
        st.last_cpu = (cpu, now);
        let pct = st.cpu_now;
        let s = slot(&mut st.ring);
        s.cpu = s.cpu.max(pct);
        s.rss = s.rss.max(rss);
    }

    pub fn series(&self) -> Vec<Value> {
        let st = self.s.lock().unwrap();
        let now = crate::now() / 60;
        (now - SLOTS + 1..=now)
            .map(|m| {
                let mut s = st.ring[(m % SLOTS) as usize];
                if s.minute != m {
                    s = Minute { minute: m, ..Default::default() };
                }
                if s.requests > 0 {
                    s.avg_ms = s.lat_sum / s.requests as f64;
                    let target = (s.requests as f64 * 0.95 + 0.5) as i64;
                    let mut acc = 0;
                    for (i, n) in s.buckets.iter().enumerate() {
                        acc += n;
                        if acc >= target {
                            s.p95_ms = if BOUNDS[i].is_finite() { BOUNDS[i] } else { 5000.0 };
                            break;
                        }
                    }
                }
                serde_json::to_value(s).unwrap()
            })
            .collect()
    }

    pub fn system(&self, data_dir: &std::path::Path) -> Value {
        let load: Vec<f64> = read("/proc/loadavg").split_whitespace().take(2).filter_map(|s| s.parse().ok()).collect();
        let (disk_total, disk_free) = disk(data_dir);
        let limit = read_int("/sys/fs/cgroup/memory.max");
        json!({
            "uptime": self.started.elapsed().as_secs(), "go_version": format!("Rust 版 {}", crate::VERSION),
            "num_cpu": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            "rss": proc_rss(), "cpu": self.s.lock().unwrap().cpu_now,
            "mem_limit": if limit > 1 << 50 { 0 } else { limit }, "mem_current": read_int("/sys/fs/cgroup/memory.current"),
            "host_mem_total": meminfo("MemTotal"), "host_mem_avail": meminfo("MemAvailable"),
            "load1": load.first().copied().unwrap_or(0.0), "load5": load.get(1).copied().unwrap_or(0.0),
            "disk_total": disk_total, "disk_free": disk_free,
        })
    }
}
