//! When the app stops: on Ctrl-C or SIGTERM, unless an agent sent it.
//!
//! An agent that fails can signal its parent, which is this app, and take
//! every worker down with it. Each signal is logged with its sender, and one
//! sent by a process this app started is ignored.

use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::SignalsInfo;
use signal_hook::iterator::exfiltrator::origin::WithOrigin;
use signal_hook::low_level::siginfo::{Cause, Origin};
use tokio::sync::oneshot;

/// Resolves when the user asks the app to stop.
pub async fn requested() {
    let (tx, rx) = oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("shutdown-signals".into())
        .spawn(move || watch(tx));
    match spawned {
        Ok(_) => {
            let _ = rx.await;
        }
        Err(e) => {
            eprintln!("shutdown: cannot watch signals ({e}); stopping on none");
            std::future::pending::<()>().await;
        }
    }
}

fn watch(tx: oneshot::Sender<()>) {
    let mut signals = match SignalsInfo::<WithOrigin>::new([SIGINT, SIGTERM]) {
        Ok(signals) => signals,
        Err(e) => {
            eprintln!("shutdown: cannot watch signals ({e}); stopping on none");
            return;
        }
    };
    for origin in &mut signals {
        let sender = origin.process.map(|p| p.pid);
        let ours = sender.is_some_and(|pid| is_descendant(pid, std::process::id(), parent_of));
        eprintln!(
            "signal {} from {}{}",
            origin.signal,
            describe(&origin, sender),
            if ours { ": one of ours, ignored" } else { "" }
        );
        if !ours {
            let _ = tx.send(());
            return;
        }
    }
}

fn describe(origin: &Origin, sender: Option<i32>) -> String {
    match (sender, &origin.cause) {
        (Some(pid), _) => {
            let cmd = std::fs::read(format!("/proc/{pid}/cmdline"))
                .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
                .unwrap_or_else(|_| "gone".into());
            format!("pid {pid} ({})", cmd.trim())
        }
        (None, Cause::Kernel) => "the terminal".into(),
        (None, _) => "an unknown sender".into(),
    }
}

/// The parent of `pid`, from `/proc`; `None` once the process is gone.
fn parent_of(pid: u32) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name, in parentheses, may itself contain spaces.
    let rest = &text[text.rfind(')')? + 2..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Whether `pid` is `root` or below it. A sender that is already gone cannot
/// be traced, and counts as a descendant: a user's own `kill` comes from a
/// shell that is still running.
fn is_descendant(pid: i32, root: u32, parent_of: impl Fn(u32) -> Option<u32>) -> bool {
    let Ok(mut at) = u32::try_from(pid) else {
        return false;
    };
    // Bounded, in case the parent links ever loop.
    for _ in 0..4096 {
        if at == root {
            return true;
        }
        match parent_of(at) {
            Some(parent) if parent > 1 => at = parent,
            Some(_) => return false,
            None => return true,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::is_descendant;

    fn tree(pid: u32) -> Option<u32> {
        match pid {
            30 => Some(20),
            20 => Some(10),
            10 => Some(1),
            40 => Some(1),
            _ => None,
        }
    }

    #[test]
    fn a_sender_below_the_app_is_ours_and_others_are_not() {
        assert!(is_descendant(30, 10, tree));
        assert!(is_descendant(10, 10, tree));
        assert!(!is_descendant(40, 10, tree));
    }

    #[test]
    fn a_sender_already_gone_is_treated_as_ours() {
        assert!(is_descendant(99, 10, tree));
    }
}
