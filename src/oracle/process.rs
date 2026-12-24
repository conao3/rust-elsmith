use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
static PARENT_DIED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
extern "C" fn parent_died(_: libc::c_int) {
    PARENT_DIED.store(true, Ordering::Relaxed);
}

/// When a process started, which tells it apart from a later one with the same ID.
#[cfg(any(target_os = "macos", test))]
type Started = (u64, u64);

/// The processes seen below a root process, including those that left its process group.
#[cfg(any(target_os = "macos", test))]
struct Descendants(std::collections::HashMap<libc::pid_t, Started>);

#[cfg(any(target_os = "macos", test))]
impl Descendants {
    fn new(root: libc::pid_t, started: impl Fn(libc::pid_t) -> Option<Started>) -> Self {
        Self(
            started(root)
                .map(|start| (root, start))
                .into_iter()
                .collect(),
        )
    }

    /// The seen processes that still run.
    fn alive(&self, started: impl Fn(libc::pid_t) -> Option<Started>) -> Vec<libc::pid_t> {
        self.0
            .iter()
            .filter(|(pid, start)| started(**pid) == Some(**start))
            .map(|(pid, _)| *pid)
            .collect()
    }

    /// Adds the children of every seen process that still runs.
    fn observe(
        &mut self,
        children: impl Fn(libc::pid_t) -> Vec<libc::pid_t>,
        started: impl Fn(libc::pid_t) -> Option<Started>,
    ) {
        let mut pending = self.alive(&started);
        while let Some(parent) = pending.pop() {
            for pid in children(parent) {
                if let Some(start) = started(pid)
                    && self.0.insert(pid, start) != Some(start)
                {
                    pending.push(pid);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::Started;

    pub fn started(pid: libc::pid_t) -> Option<Started> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let read = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        (read == size).then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
    }

    pub fn children(parent: libc::pid_t) -> Vec<libc::pid_t> {
        let mut pids: Vec<libc::pid_t> = vec![0; 1024];
        let size = size_of_val(pids.as_slice()) as libc::c_int;
        let count = unsafe { libc::proc_listchildpids(parent, pids.as_mut_ptr().cast(), size) };
        pids.truncate(usize::try_from(count).unwrap_or(0));
        pids.retain(|pid| *pid > 0);
        pids
    }

    /// Kills the seen processes and the children they still start.
    pub fn kill(mut seen: super::Descendants) {
        let deadline = super::Instant::now() + super::Duration::from_millis(500);
        while super::Instant::now() < deadline {
            seen.observe(children, started);
            let alive = seen.alive(started);
            if alive.is_empty() {
                break;
            }
            for pid in alive {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            std::thread::sleep(super::Duration::from_millis(5));
        }
    }
}

fn parent_is_dead() -> bool {
    #[cfg(target_os = "linux")]
    {
        PARENT_DIED.load(Ordering::Relaxed)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub fn supervise(emacs: &OsStr, parent: libc::pid_t) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        PARENT_DIED.store(false, Ordering::Relaxed);
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = parent_died as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0
                || libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
    if unsafe { libc::getppid() } != parent {
        return Ok(false);
    }
    let stderr = File::create("stderr.log").map_or_else(|_| Stdio::null(), Stdio::from);
    let mut emacs = Command::new(emacs)
        .args(["-Q", "--batch", "-l", "./pass.el"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .process_group(0)
        .spawn()?;
    let group = emacs.id() as libc::pid_t;
    #[cfg(target_os = "macos")]
    let mut seen = Descendants::new(group, macos::started);
    let mut control = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let stopped = loop {
        let polled = unsafe { libc::poll(&mut control, 1, 20) };
        #[cfg(target_os = "macos")]
        seen.observe(macos::children, macos::started);
        if polled < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted && !parent_is_dead()
            {
                continue;
            }
            break false;
        }
        if polled > 0 || parent_is_dead() {
            break false;
        }
        // WNOWAIT keeps the process group ID reserved until after the kill.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let ready = unsafe {
            libc::waitid(
                libc::P_PID,
                group as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if ready == -1 || unsafe { info.si_pid() } != 0 {
            break ready == 0;
        }
    };
    unsafe { libc::kill(-group, libc::SIGKILL) };
    let wait_deadline = Instant::now() + Duration::from_millis(500);
    let status = loop {
        match emacs.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < wait_deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) => {
                let _ = emacs.kill();
                break emacs.wait();
            }
            Err(err) => break Err(err),
        }
    };
    #[cfg(target_os = "linux")]
    reap_adopted();
    #[cfg(target_os = "macos")]
    macos::kill(seen);
    Ok(stopped && status?.success())
}

#[cfg(target_os = "linux")]
fn reap_adopted() {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if let Ok(children) = std::fs::read_to_string("/proc/thread-self/children") {
            for pid in children
                .split_whitespace()
                .filter_map(|pid| pid.parse().ok())
            {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        if unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } == -1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn descendants_outlive_their_parents_but_not_their_process_ids() {
        // Each process maps to its parent and its start time.
        let mut table = HashMap::from([
            (10, (1, (1, 0))),
            (11, (10, (2, 0))),
            (12, (11, (3, 0))),
            (20, (1, (1, 0))),
        ]);
        type Table = HashMap<libc::pid_t, (libc::pid_t, Started)>;
        let started = |table: &Table, pid| table.get(&pid).map(|process| process.1);
        let children = |table: &Table, parent| {
            let children = table.iter().filter(|(_, process)| process.0 == parent);
            children.map(|(pid, _)| *pid).collect::<Vec<_>>()
        };
        let observe = |seen: &mut Descendants, table: &Table| {
            seen.observe(|pid| children(table, pid), |pid| started(table, pid));
            let mut alive = seen.alive(|pid| started(table, pid));
            alive.sort();
            alive
        };
        let mut seen = Descendants::new(10, |pid| started(&table, pid));
        assert_eq!(observe(&mut seen, &table), [10, 11, 12]);

        // Process 12 loses its parent and starts a child of its own.
        table.remove(&11);
        table.insert(12, (1, (3, 0)));
        table.insert(13, (12, (4, 0)));
        assert_eq!(observe(&mut seen, &table), [10, 12, 13]);

        // An unrelated process reuses the ID 12 and has a child.
        table.insert(12, (1, (9, 0)));
        table.insert(14, (12, (10, 0)));
        assert_eq!(observe(&mut seen, &table), [10, 13]);
    }
}
