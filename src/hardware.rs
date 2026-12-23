//! How busy the machines are: this Mac, and optionally a second machine over ssh (a build server, a
//! shared dev PC). CPU, memory and GPU, read with the systems' own tools. Nothing is changed on
//! either machine.

use crate::config::Ctx;
use crate::util::now_secs;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub name: String,
    /// False when it could not be asked (the machine switched off, no network).
    pub reachable: bool,
    /// The load of the last minute, and how many CPU threads share it.
    pub load: f32,
    pub threads: u32,
    /// How busy the CPU really was over the last second, in percent, when the machine says
    /// (`/proc/stat` read twice). The load also counts what waits for the CPU, and over a minute.
    pub busy: Option<f32>,
    pub ram_total_gb: f32,
    pub ram_free_gb: f32,
    /// How busy the GPU is, in percent, when the machine says.
    pub gpu: Option<f32>,
    /// The GPU's own memory, in MiB (a graphics card's; a Mac shares its memory).
    pub vram_used: Option<u32>,
    pub vram_total: Option<u32>,
    /// What the machine says about itself, from its capacity file (`busy: a CI run has it`).
    pub note: String,
    /// Epoch seconds of the reading.
    pub seen: u64,
}

impl Machine {
    /// CPU use in percent: what the CPU did over the last second, or else the load against the
    /// number of threads.
    pub fn cpu(&self) -> f32 {
        if let Some(busy) = self.busy {
            return busy.clamp(0.0, 100.0);
        }
        if self.threads == 0 {
            return 0.0;
        }
        (self.load / self.threads as f32 * 100.0).clamp(0.0, 100.0)
    }

    /// Memory in use, in percent.
    pub fn ram(&self) -> f32 {
        if self.ram_total_gb <= 0.0 {
            return 0.0;
        }
        ((self.ram_total_gb - self.ram_free_gb) / self.ram_total_gb * 100.0).clamp(0.0, 100.0)
    }

    pub fn to_json(&self) -> serde_json::Value {
        // (Rounded as 64-bit numbers, so that 8.2 is written as 8.2.)
        let tenth = |x: f32| (x as f64 * 10.0).round() / 10.0;
        let whole = |x: f32| (x as f64).round();
        serde_json::json!({
            "name": self.name,
            "reachable": self.reachable,
            "cpu": whole(self.cpu()),
            "load": tenth(self.load),
            "threads": self.threads,
            "ram": whole(self.ram()),
            "ram_free_gb": tenth(self.ram_free_gb),
            "ram_total_gb": whole(self.ram_total_gb),
            "gpu": self.gpu.map(whole),
            "vram_used": self.vram_used,
            "vram_total": self.vram_total,
            "note": self.note,
            "age": now_secs().saturating_sub(self.seen),
        })
    }

    /// One line for a terminal.
    pub fn line(&self) -> String {
        if !self.reachable {
            return format!("{:<8} not reachable", self.name);
        }
        let gpu = match (self.gpu, self.vram_used, self.vram_total) {
            (Some(gpu), Some(used), Some(total)) => format!("GPU {gpu:.0}% ({:.1} of {:.0} GB)", used as f32 / 1024.0, total as f32 / 1024.0),
            (Some(gpu), _, _) => format!("GPU {gpu:.0}%"),
            _ => "GPU –".to_string(),
        };
        let note = if self.note.is_empty() { String::new() } else { format!("   · {}", self.note) };
        format!(
            "{:<8} CPU {:>3.0}% (load {:.1} of {})   RAM {:>3.0}% ({:.1} of {:.0} GB free)   {gpu}{note}",
            self.name,
            self.cpu(),
            self.load,
            self.threads,
            self.ram(),
            self.ram_free_gb,
            self.ram_total_gb
        )
    }
}

fn run(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => return None,
        }
    }
    let out = child.wait_with_output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// `vm_stat`: memory that can be given to a program at once (free, inactive, speculative), in GB.
pub fn mac_free_gb(vm_stat: &str) -> Option<f32> {
    let page: f64 = vm_stat.lines().next()?.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
    let pages = |name: &str| -> f64 {
        vm_stat.lines().find(|l| l.starts_with(name)).and_then(|l| l.rsplit(':').next()).and_then(|n| n.trim().trim_end_matches('.').parse().ok()).unwrap_or(0.0)
    };
    let free = pages("Pages free") + pages("Pages inactive") + pages("Pages speculative");
    Some((free * page / 1_073_741_824.0) as f32)
}

/// `ioreg -c IOAccelerator`: how busy the Mac's GPU is.
pub fn mac_gpu(ioreg: &str) -> Option<f32> {
    ioreg.split("\"Device Utilization %\"=").nth(1)?.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// This machine. (A Mac; elsewhere it is reported as not readable.)
pub fn here() -> Machine {
    let mut machine = Machine { name: "Mac".into(), seen: now_secs(), ..Machine::default() };
    let quick = Duration::from_secs(3);
    let Some(sysctl) = run("/usr/sbin/sysctl", &["-n", "vm.loadavg", "hw.ncpu", "hw.memsize"], quick) else { return machine };
    let numbers: Vec<f64> = sysctl.split_whitespace().filter_map(|n| n.parse().ok()).collect();
    // `{ 2.32 2.92 3.05 }`, then the threads, then the memory in bytes.
    if numbers.len() < 5 {
        return machine;
    }
    machine.load = numbers[0] as f32;
    machine.threads = numbers[3] as u32;
    machine.ram_total_gb = (numbers[4] / 1_073_741_824.0) as f32;
    machine.ram_free_gb = run("/usr/bin/vm_stat", &[], quick).and_then(|text| mac_free_gb(&text)).unwrap_or(0.0);
    machine.gpu = run("/usr/sbin/ioreg", &["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"], quick).and_then(|text| mac_gpu(&text));
    machine.reachable = true;
    machine
}

/// What is asked of the second machine, as `KEY=value` lines. When the session there runs in a
/// container, the container sees only its own share of the CPU and the memory: the machine's own
/// numbers can then be taken from a capacity file the host writes (`remote_capacity_file`: lines
/// such as `LOAD1=35.2`, `CPU_PCT=87`, `MEM_AVAIL_GB=36`, `STATE=busy`, `WHY="a CI run has it"`) and from `/sys`
/// (all CPU threads). Without that file, the machine's (or container's) own view is used.
fn remote_command(capacity_file: &str) -> String {
    let capacity = if capacity_file.is_empty() { String::new() } else { format!("cat '{capacity_file}' 2>/dev/null; ") };
    // `/proc/stat` twice, a second apart: the CPU's own counters, for how busy it is now. (In an
    // LXC container lxcfs shows the host's counters for the container's CPUs.)
    format!("{capacity}echo \"STAT1=$(head -1 /proc/stat)\"; sleep 1; echo \"STAT2=$(head -1 /proc/stat)\"; echo \"CPUS=$(cat /sys/devices/system/cpu/present 2>/dev/null)\"; echo \"NPROC=$(nproc)\"; echo \"LOADAVG=$(cut -d' ' -f1 /proc/loadavg)\"; awk '/MemTotal/{{t=$2}}/MemAvailable/{{a=$2}}END{{print \"MEMKB=\" t \" \" a}}' /proc/meminfo; echo \"GPU=$(nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total --format=csv,noheader,nounits 2>/dev/null | head -1)\"")
}

/// How many CPU threads a range such as `0-31` or `0-7,16-23` names.
fn threads_in(ranges: &str) -> u32 {
    ranges
        .split(',')
        .filter_map(|part| {
            let (from, to) = part.trim().split_once('-').unwrap_or((part.trim(), part.trim()));
            Some(to.parse::<u32>().ok()?.checked_sub(from.parse::<u32>().ok()?)? + 1)
        })
        .sum()
}

/// How busy the CPU was between two `cpu …` lines of `/proc/stat`, in percent: the time not
/// idle (idle and iowait are idle) against all the time, guest time left out (it is counted in user).
fn busy_between(first: &str, second: &str) -> Option<f32> {
    let ticks = |line: &str| -> Option<Vec<u64>> {
        let mut words = line.split_whitespace();
        (words.next()? == "cpu").then_some(())?;
        let numbers: Vec<u64> = words.take(8).map(|n| n.parse().ok()).collect::<Option<_>>()?;
        (numbers.len() >= 4).then_some(numbers)
    };
    let (a, b) = (ticks(first)?, ticks(second)?);
    let delta: Vec<u64> = a.iter().zip(&b).map(|(x, y)| y.saturating_sub(*x)).collect();
    let all: u64 = delta.iter().sum();
    let idle = delta[3] + delta.get(4).copied().unwrap_or(0);
    (all > 0).then(|| (all - idle) as f32 / all as f32 * 100.0)
}

/// The second machine's answer. `host_ram_gb`: the machine's memory, for when the answer comes
/// from inside a container that cannot see it (0: take what the answer says).
pub fn parse_remote(name: &str, out: &str, host_ram_gb: u32) -> Option<Machine> {
    let value = |key: &str| out.lines().find_map(|l| l.trim().strip_prefix(key).and_then(|rest| rest.strip_prefix('='))).map(|v| v.trim().trim_matches('"').to_string());
    let number = |key: &str| value(key).and_then(|v| v.parse::<f32>().ok());
    let load = number("LOAD1").or_else(|| number("LOADAVG"))?;
    let threads = value("CPUS").map(|r| threads_in(&r)).filter(|n| *n > 0).or_else(|| number("NPROC").map(|n| n as u32))?;
    let own: Vec<f32> = value("MEMKB").map(|v| v.split_whitespace().filter_map(|n| n.parse().ok()).collect()).unwrap_or_default();
    let (total, free) = match (number("MEM_AVAIL_GB"), own.first(), own.get(1)) {
        // The host's own word on its free memory, against the machine's size.
        (Some(free), _, _) if host_ram_gb > 0 => (host_ram_gb as f32, free),
        (_, Some(total), Some(free)) => (total / 1_048_576.0, free / 1_048_576.0),
        _ => return None,
    };
    let gpu: Vec<f32> = value("GPU").map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect()).unwrap_or_default();
    let note = match (value("STATE"), value("WHY")) {
        (Some(state), Some(why)) if !why.is_empty() => format!("{state}: {why}"),
        (Some(state), _) if state != "free" && !state.is_empty() => state,
        _ => String::new(),
    };
    Some(Machine {
        name: name.to_string(),
        reachable: true,
        load,
        threads,
        // The host's own word (all of its threads) first; else the counters the answer brought (in a
        // container: only the threads it may use).
        busy: number("CPU_PCT").or_else(|| value("STAT1").zip(value("STAT2")).and_then(|(a, b)| busy_between(&a, &b))),
        ram_total_gb: total,
        ram_free_gb: free.min(total),
        gpu: gpu.first().copied(),
        vram_used: gpu.get(1).map(|n| *n as u32),
        vram_total: gpu.get(2).map(|n| *n as u32),
        note,
        seen: now_secs(),
    })
}

/// The second machine to show, from the config: its ssh name and the name to show it under.
/// None when `remote_host` is empty.
pub struct Remote {
    pub host: String,
    pub name: String,
    pub ram_gb: u32,
    pub capacity_file: String,
}

pub fn remote(ctx: &Ctx) -> Option<Remote> {
    let host = ctx.cfg.remote_host.trim();
    // An ssh name, nothing that ssh could read as an option or a second command.
    if host.is_empty() || host.starts_with('-') || !host.chars().all(|c| c.is_ascii_alphanumeric() || "._-@".contains(c)) {
        return None;
    }
    let file = ctx.cfg.remote_capacity_file.trim();
    let file = if file.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c)) { file } else { "" };
    let name = ctx.cfg.remote_name.trim();
    Some(Remote { host: host.to_string(), name: if name.is_empty() { host.to_string() } else { name.to_string() }, ram_gb: ctx.cfg.remote_ram_gb, capacity_file: file.to_string() })
}

/// The second machine, asked over ssh (never a password prompt: it fails instead).
pub fn ask(remote: &Remote) -> Machine {
    ask_through(remote, None)
}

/// The same, over one ssh connection that is kept open (`control`: the socket's path) so that a
/// reading every few seconds does not log in again each time (through a jump host, that is most of
/// the time a reading takes). The connection closes itself a minute after the last reading.
pub fn ask_through(remote: &Remote, control: Option<&std::path::Path>) -> Machine {
    let unreachable = Machine { name: remote.name.clone(), seen: now_secs(), ..Machine::default() };
    let mut args: Vec<String> = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"].iter().map(|s| s.to_string()).collect();
    if let Some(path) = control {
        for option in ["ControlMaster=auto".to_string(), format!("ControlPath={}", path.display()), "ControlPersist=60".to_string()] {
            args.push("-o".into());
            args.push(option);
        }
    }
    args.push(remote.host.clone());
    args.push(remote_command(&remote.capacity_file));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run("/usr/bin/ssh", &args, Duration::from_secs(14))
        .and_then(|out| parse_remote(&remote.name, &out, remote.ram_gb))
        .unwrap_or(unreachable)
}

/// Both machines, read now.
pub fn both(ctx: &Ctx) -> Vec<Machine> {
    let mut machines = vec![here()];
    if let Some(remote) = remote(ctx) {
        machines.push(ask(&remote));
    }
    machines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_second_machine_answers() {
        // From inside a container, while a CI run has the machine: the container sees 12 threads
        // and its own memory; the host's capacity file and /sys say what the machine itself has.
        let answer = "TS=1796295258\nMEM_AVAIL_GB=36\nRESERVE_GB=4\nLOAD1=35.17\nSTATE=busy\nWHY=\"a CI run has it\"\nCPUS=0-31\nNPROC=12\nLOADAVG=35.17\nMEMKB=55574528 55384687\nGPU=3, 337, 24576\n";
        let machine = parse_remote("devbox", answer, 64).unwrap();
        assert_eq!((machine.name.as_str(), machine.reachable, machine.threads), ("devbox", true, 32));
        assert_eq!(machine.cpu(), 100.0, "a load above the number of threads is all of the CPU");
        assert_eq!((machine.ram_total_gb, machine.ram_free_gb, machine.ram().round()), (64.0, 36.0, 44.0));
        assert_eq!((machine.gpu, machine.vram_used, machine.vram_total), (Some(3.0), Some(337), Some(24576)));
        assert_eq!(machine.note, "busy: a CI run has it");
        assert!(machine.line().contains("GPU 3% (0.3 of 24 GB)") && machine.line().ends_with("· busy: a CI run has it"), "{}", machine.line());
        // Another Linux machine: no host file, no graphics card. Its own view is all there is.
        let plain = parse_remote("devbox", "CPUS=0-7\nNPROC=8\nLOADAVG=0.50\nMEMKB=16777216 8388608\nGPU=\n", 0).unwrap();
        assert_eq!((plain.gpu, plain.threads, plain.cpu().round(), plain.ram().round(), plain.note.as_str()), (None, 8, 6.0, 50.0, ""));
        assert_eq!(threads_in("0-7,16-23"), 16);
        assert!(parse_remote("devbox", "Permission denied", 64).is_none());
        assert!(parse_remote("devbox", "", 64).is_none());
        // The command asks for the capacity file only when there is one, quoted.
        assert!(remote_command("/srv/capacity").starts_with("cat '/srv/capacity' 2>/dev/null; echo"));
        assert!(remote_command("").starts_with("echo \"STAT1="));
    }

    #[test]
    fn how_busy_the_cpu_really_is() {
        // A load of 41 on 32 threads, while the CPU was busy 88.5% of the last second: that, not 100.
        let answer = "LOAD1=41.0\nMEM_AVAIL_GB=28\nSTAT1=cpu  28568536 6333 3448103 45731280 377828 0 68968 0 0 0\nSTAT2=cpu  28571236 6334 3448533 45731680 377836 0 68978 0 0 0\nCPUS=0-31\nNPROC=28\nLOADAVG=41.0\nMEMKB=55574528 29385141\nGPU=0, 20837, 24576\n";
        let machine = parse_remote("bigbox", answer, 64).unwrap();
        assert_eq!(machine.cpu().round(), 89.0);
        assert_eq!(machine.load, 41.0);
        // The host's capacity file knows all of its threads: its word is taken.
        let host = parse_remote("bigbox", &format!("CPU_PCT=87\n{answer}"), 64).unwrap();
        assert_eq!(host.cpu(), 87.0);
        // Without the counters (an older answer), the load as before.
        let old = parse_remote("bigbox", "LOAD1=16.0\nMEM_AVAIL_GB=28\nCPUS=0-31\nMEMKB=1 1\n", 64).unwrap();
        assert_eq!((old.busy, old.cpu()), (None, 50.0));
        assert_eq!(busy_between("cpu 10 0 10 80 0", "cpu 10 0 10 80 0"), None, "no time between them");
        assert_eq!(busy_between("intr 1 2 3 4", "intr 5 6 7 8"), None);
    }

    #[test]
    fn this_macs_own_numbers() {
        let vm_stat = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               34297.\nPages active:                            539528.\nPages inactive:                          539513.\nPages speculative:                         1827.\nPages wired down:                        225127.\n";
        assert_eq!((mac_free_gb(vm_stat).unwrap() * 10.0).round(), 88.0, "free, inactive and speculative pages");
        assert_eq!(mac_gpu("\"PerformanceStatistics\" = {\"Alloc system memory\"=9224863744,\"Device Utilization %\"=15,\"In use system memory\"=1059241984}"), Some(15.0));
        assert_eq!(mac_gpu("no accelerator here"), None);
        let unreachable = Machine { name: "devbox".into(), ..Machine::default() };
        assert_eq!(unreachable.line(), "devbox   not reachable");
        assert_eq!(unreachable.to_json()["reachable"], false);
        let mac = Machine { name: "Mac".into(), reachable: true, load: 3.44, threads: 12, ram_total_gb: 24.0, ram_free_gb: 8.2, gpu: Some(14.6), ..Machine::default() };
        assert_eq!(mac.to_json()["ram_free_gb"].to_string(), "8.2");
        assert_eq!((mac.to_json()["load"].to_string(), mac.to_json()["gpu"].to_string(), mac.to_json()["cpu"].to_string()), ("3.4".to_string(), "15.0".to_string(), "29.0".to_string()));
    }
}
