//! Follows the board's change feed with long polls on a thread of its own.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::StreamExt as _;
use gpui_kit::{Context, Task, Window};
use neon_kamio::{Client, Error, factory::FEED_WAIT};

use super::Factory;

pub(super) enum Report {
    Changed {
        cards: Vec<String>,
        /// Changes were missed, so everything may have changed.
        reset: bool,
    },
    Offline(String),
    Online,
    /// Kamio refused the feed: signed out, or no longer a member.
    Ended,
}

/// The feed for as long as this lives. A request already held by the server is left
/// to finish, within its wait, and nothing more is asked.
pub(super) struct Feeder {
    stop: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Feeder {
    pub fn start(client: Client, window: &mut Window, cx: &mut Context<Factory>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (send, mut reports) = unbounded();
        let flag = stop.clone();
        std::thread::spawn(move || follow(&client, &flag, &send));
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(report) = reports.next().await {
                if this
                    .update_in(cx, |this, window, cx| this.on_feed(report, window, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
        Self { stop, _task: task }
    }
}

fn follow(client: &Client, stop: &AtomicBool, send: &UnboundedSender<Report>) {
    let mut after = None;
    let mut failures = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let result = client.factory_feed(after, if after.is_some() { FEED_WAIT } else { 0 });
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let report = match result {
            Ok(feed) => {
                let first = after.is_none();
                after = Some(feed.cursor);
                if failures > 0 {
                    failures = 0;
                    let _ = send.unbounded_send(Report::Online);
                }
                if first || (feed.changes.is_empty() && !feed.reset) {
                    continue;
                }
                Report::Changed {
                    cards: feed.changes.into_iter().map(|c| c.card).collect(),
                    reset: feed.reset,
                }
            }
            Err(Error::SignedOut | Error::NotFound(_) | Error::Server { status: 403, .. }) => {
                let _ = send.unbounded_send(Report::Ended);
                return;
            }
            Err(error) => {
                failures += 1;
                if send
                    .unbounded_send(Report::Offline(error.to_string()))
                    .is_err()
                {
                    return;
                }
                // Back off, but notice a stop soon.
                let pause = Duration::from_secs(u64::from(failures.min(6)) * 5);
                let mut waited = Duration::ZERO;
                while waited < pause && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(500));
                    waited += Duration::from_millis(500);
                }
                continue;
            }
        };
        if send.unbounded_send(report).is_err() {
            return;
        }
    }
}
