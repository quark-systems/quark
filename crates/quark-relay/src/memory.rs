//! Keeping a worker host inside its memory.
//!
//! A Quark Cluster's worker host is a sandbox that is killed as a whole when
//! it goes over its memory limit, with every worker on it and the files they
//! have not saved. Nothing in it does what a Linux kernel does on a full
//! machine, which is to end the one process that takes the most. So
//! [`watch`] does: from [`FULL`] on it ends the largest command that a worker
//! runs, and says so on that command's stderr, where its agent reads why.
//!
//! There is no fixed limit per worker: one that is alone on a host may use
//! all of it. Agents themselves are never ended, only what they started
//! apart from their own process group, which is how the harnesses run
//! commands. When memory is taken by agents or by files, there is nothing to
//! end, and the log says what takes it.
//!
//! It runs in `quark-relay accept`, so also while no core is connected. On a
//! person's own machine the kernel does this.

use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

/// Share of its memory in use, as the sandbox counts it, from which a host
/// is about to be lost. What the sandbox is killed for is more than that:
/// memory its processes have just freed counts until gVisor has given it
/// back, and so does what gVisor needs for each process. In a build, which
/// starts and ends many, that is gigabytes: a 24 GiB host was killed with
/// 87% in use by its own count two minutes before, and this never saw 90%.
const FULL: f64 = 0.8;
/// How often memory is looked at.
const EVERY: Duration = Duration::from_secs(1);
/// How long the memory of an ended command has to come back.
const SETTLE: Duration = Duration::from_secs(3);
/// A command smaller than this is left: ending it would not help.
const WORTH_IT: u64 = 256 << 20;
/// How often it is logged that there is nothing to end.
const SAY_EVERY: Duration = Duration::from_secs(60);
/// The task a worker's processes belong to (`quark_supervisor::launch`).
const TASK: &str = "QUARK_TASK";

/// A host's memory, in bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Memory {
    used: u64,
    total: u64,
}

impl Memory {
    fn read(proc: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(proc.join("meminfo")).ok()?;
        let kb = |name: &str| {
            text.lines().find_map(|l| {
                let rest = l.strip_prefix(name)?.strip_prefix(':')?;
                rest.split_whitespace().next()?.parse::<u64>().ok()
            })
        };
        let total = kb("MemTotal").filter(|t| *t > 0)? << 10;
        Some(Self {
            used: total.saturating_sub(kb("MemAvailable")? << 10),
            total,
        })
    }

    fn full(&self) -> bool {
        self.used as f64 >= self.total as f64 * FULL
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Process {
    pid: i32,
    parent: i32,
    group: i32,
    name: String,
    rss: u64,
    /// The task whose worker started it.
    task: Option<String>,
}

fn processes(proc: &Path) -> Vec<Process> {
    let page = rustix::param::page_size() as u64;
    std::fs::read_dir(proc)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let pid: i32 = e.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
            let (head, rest) = stat.rsplit_once(')')?;
            let fields: Vec<&str> = rest.split_whitespace().collect();
            let environ = std::fs::read(e.path().join("environ")).unwrap_or_default();
            let task = environ.split(|b| *b == 0).find_map(|v| {
                let v = v.strip_prefix(TASK.as_bytes())?.strip_prefix(b"=")?;
                Some(String::from_utf8_lossy(v).into_owned())
            });
            Some(Process {
                pid,
                parent: fields.get(1)?.parse().ok()?,
                group: fields.get(2)?.parse().ok()?,
                name: head.split_once('(')?.1.to_string(),
                rss: fields.get(21)?.parse::<u64>().ok()? * page,
                task,
            })
        })
        .collect()
}

/// One command a worker runs: a process group.
#[derive(Debug, PartialEq)]
struct Command {
    group: i32,
    task: String,
    /// Its largest process.
    name: String,
    rss: u64,
    pids: Vec<i32>,
}

/// What the workers run apart from their agents, largest first.
fn commands(all: &[Process]) -> Vec<Command> {
    let tmux: HashSet<i32> = all
        .iter()
        .filter(|p| p.name.starts_with("tmux"))
        .map(|p| p.pid)
        .collect();
    // An agent is what tmux started for a task.
    let agents: Vec<&Process> = all
        .iter()
        .filter(|p| p.task.is_some() && tmux.contains(&p.parent))
        .collect();
    let own: HashSet<i32> = agents.iter().map(|p| p.group).collect();
    // Of a task whose agent isn't there to be told apart, nothing is taken.
    let known: HashSet<&str> = agents.iter().filter_map(|p| p.task.as_deref()).collect();
    let mut found: BTreeMap<i32, Vec<&Process>> = BTreeMap::new();
    for p in all {
        if p.group > 1 && !own.contains(&p.group) {
            found.entry(p.group).or_default().push(p);
        }
    }
    let mut out: Vec<Command> = found
        .into_iter()
        .filter_map(|(group, members)| {
            // Every member is the worker's, or the group is left alone.
            let task = members[0].task.clone()?;
            if !known.contains(task.as_str())
                || members.iter().any(|p| p.task.as_ref() != Some(&task))
            {
                return None;
            }
            Some(Command {
                group,
                task,
                name: members.iter().max_by_key(|p| p.rss)?.name.clone(),
                rss: members.iter().map(|p| p.rss).sum(),
                pids: members.iter().map(|p| p.pid).collect(),
            })
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.rss));
    out
}

fn gib(b: u64) -> String {
    format!("{:.1}", b as f64 / (1u64 << 30) as f64)
}

/// Write `text` where `c` writes its errors, if that can be done at once.
fn tell(proc: &Path, c: &Command, text: &str) {
    // Its first process has the output its agent reads.
    let pid = c.pids.iter().find(|p| **p == c.group).or(c.pids.first());
    let Some(pid) = pid else { return };
    let opened = std::fs::OpenOptions::new()
        .append(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(proc.join(pid.to_string()).join("fd/2"));
    if let Ok(mut f) = opened {
        let _ = f.write_all(text.as_bytes());
    }
}

/// End the largest command of at least `worth_it` bytes, if there is one.
fn relieve(proc: &Path, memory: Memory, worth_it: u64) -> Option<Command> {
    let largest = commands(&processes(proc)).into_iter().next()?;
    if largest.rss < worth_it {
        return None;
    }
    tell(
        proc,
        &largest,
        &format!(
            "\nQuark ended this command ({}): it used {} GiB, and this machine was almost out of memory \
             ({} of {} GiB), which would have ended every worker on it. Run it again in smaller parts or with \
             fewer jobs at once.\n",
            largest.name,
            gib(largest.rss),
            gib(memory.used),
            gib(memory.total),
        ),
    );
    let group = rustix::process::Pid::from_raw(largest.group)?;
    match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
        Ok(()) => Some(largest),
        Err(e) => {
            tracing::warn!(task = %largest.task, error = %e, "could not end a worker's command");
            None
        }
    }
}

/// Watch this host's memory for good.
pub async fn watch() {
    let proc = Path::new("/proc");
    let mut said: Option<Instant> = None;
    loop {
        tokio::time::sleep(EVERY).await;
        let Some(memory) = Memory::read(proc).filter(Memory::full) else {
            continue;
        };
        let ended = tokio::task::spawn_blocking(move || relieve(proc, memory, WORTH_IT)).await;
        let (used, total) = (gib(memory.used), gib(memory.total));
        if let Ok(Some(c)) = ended {
            tracing::warn!(task = %c.task, command = %c.name, command_gib = %gib(c.rss), used_gib = %used, total_gib = %total, "almost out of memory; ended a worker's largest command");
            tokio::time::sleep(SETTLE).await;
        } else if said.is_none_or(|at| at.elapsed() >= SAY_EVERY) {
            said = Some(Instant::now());
            let all = processes(proc);
            let of = |agents: bool| -> u64 {
                all.iter()
                    .filter(|p| p.task.is_some() == agents)
                    .map(|p| p.rss)
                    .sum()
            };
            tracing::warn!(used_gib = %used, total_gib = %total, workers_gib = %gib(of(true)), others_gib = %gib(of(false)), "almost out of memory, and no worker's command is large enough to end; the rest is files");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt as _;

    const MIB: u64 = 1 << 20;

    fn p(pid: i32, parent: i32, group: i32, name: &str, mib: u64, task: Option<&str>) -> Process {
        Process {
            pid,
            parent,
            group,
            name: name.into(),
            rss: mib * MIB,
            task: task.map(Into::into),
        }
    }

    #[test]
    fn the_largest_command_is_found_and_no_agent_is_one() {
        let all = [
            p(1, 0, 1, "bash", 5, None),
            p(10, 1, 10, "tmux: server", 5, None),
            // An agent and its tool server, in its own group.
            p(20, 10, 20, "claude", 4000, Some("a")),
            p(21, 20, 20, "node", 3000, Some("a")),
            // Two commands: a build, whose parts count together, and a server left behind.
            p(30, 20, 30, "bash", 1, Some("a")),
            p(31, 30, 30, "rustc", 900, Some("a")),
            p(32, 30, 30, "rustc", 800, Some("a")),
            p(40, 1, 40, "java", 1500, Some("a")),
            // Not a worker's, a worker whose agent isn't there, and a group of both.
            p(50, 1, 50, "dolt", 9000, None),
            p(60, 1, 60, "node", 9000, Some("gone")),
            p(70, 20, 70, "node", 9000, Some("a")),
            p(71, 1, 70, "node", 1, None),
        ];
        let found = commands(&all);
        let got: Vec<_> = found
            .iter()
            .map(|c| (c.group, c.name.as_str(), c.rss / MIB))
            .collect();
        assert_eq!(got, [(30, "rustc", 1701), (40, "java", 1500)]);
    }

    #[test]
    fn a_host_is_full_well_before_its_own_count_says_so() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Memory::read(dir.path()), None);
        let write = |available: u64| {
            let text = format!("MemTotal: 1000 kB\nMemFree: 1 kB\nMemAvailable: {available} kB\n");
            std::fs::write(dir.path().join("meminfo"), text).unwrap();
            Memory::read(dir.path()).unwrap()
        };
        assert!(!write(201).full());
        assert!(write(200).full());
    }

    /// Real processes, set up as tmux and a harness do. Only they are looked
    /// at: this machine's own are not in the `/proc` given.
    #[test]
    fn a_large_command_is_ended_and_told_why_while_its_agent_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        // The kernel names a process after its file.
        std::fs::copy("/bin/sh", at("tmux")).unwrap();
        let script = r#"
            QUARK_TASK=t-1 setsid sh -c '
                setsid sh -c "head -c 300000000 /dev/zero | tail -n 1 | sleep 60" 2>"$D/said" &
                wait $!; echo $? > "$D/code"; sleep 60; : ' &
            wait"#;
        let mut tmux = std::process::Command::new(at("tmux"))
            .args(["-c", script])
            .env("D", dir.path())
            .env_remove(TASK)
            .process_group(0)
            .spawn()
            .unwrap();
        let proc = at("proc");
        std::fs::create_dir(&proc).unwrap();
        let mine = |root: i32| {
            let all = processes(Path::new("/proc"));
            let mut pids = HashSet::from([root]);
            while let Some(p) = all
                .iter()
                .find(|p| pids.contains(&p.parent) && !pids.contains(&p.pid))
            {
                pids.insert(p.pid);
            }
            pids
        };
        let memory = Memory {
            used: 95,
            total: 100,
        };
        let mut ended = None;
        let mut pids = HashSet::new();
        for _ in 0..200 {
            std::thread::sleep(Duration::from_millis(50));
            pids = mine(tmux.id() as i32);
            for pid in &pids {
                let _ =
                    std::os::unix::fs::symlink(format!("/proc/{pid}"), proc.join(pid.to_string()));
            }
            ended = relieve(&proc, memory, 200 * MIB);
            if ended.is_some() {
                break;
            }
        }
        let code = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::read_to_string(at("code"))
                .ok()
                .filter(|c| !c.is_empty())
        });
        let left = mine(tmux.id() as i32);
        for pid in &pids {
            if let Some(pid) = rustix::process::Pid::from_raw(*pid) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
        let _ = tmux.kill();
        let _ = tmux.wait();
        let ended = ended.expect("the command was ended");
        assert_eq!((ended.task.as_str(), ended.name.as_str()), ("t-1", "tail"));
        assert_eq!(
            code.as_deref().map(str::trim),
            Some("137"),
            "as the agent sees it"
        );
        assert!(left.len() > 1, "its agent goes on");
        let said = std::fs::read_to_string(at("said")).unwrap();
        assert!(said.contains("Quark ended this command (tail)"), "{said}");
    }
}
