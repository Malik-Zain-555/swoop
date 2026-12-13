//! The two things Swoop asks the internet on its own account, both at most once a day: whether there is a new
//! version, and, if the user agrees, to be counted.
//!
//! Counting works without any identifier. A copy fetches a tiny file that stands for "first time today", and others
//! for "first time this week" and "this month" when that is so. GitHub counts how often each was fetched, which
//! gives daily, weekly and monthly users, and nobody can tell which reports came from the same computer.

use crate::{core::Core, settings::Settings};
use hyper_dl::util::day;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// "owner/name" on GitHub, set when building. Without it nothing is ever sent.
const REPO: Option<&str> = option_env!("SWOOP_REPO");
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn counts() -> bool {
    REPO.is_some_and(|r| !r.is_empty())
}

fn today() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64 / 86_400)
}

/// The files to fetch on a day, given the day of the last report.
fn report(today: i64, last: Option<i64>) -> Vec<String> {
    if last.is_some_and(|l| l >= today) {
        return vec![];
    }
    // Day 0 was a Thursday, and weeks start on Monday.
    let week = |d: i64| (d + 3).div_euclid(7);
    let month = |d: i64| day(d * 86_400)[..7].to_string();
    let periods = [
        ("day", true),
        ("week", last.is_none_or(|l| week(l) != week(today))),
        ("month", last.is_none_or(|l| month(l) != month(today))),
        ("new", last.is_none()),
    ];
    periods.into_iter().filter(|(_, is)| *is).map(|(p, _)| format!("{p}-{}.txt", std::env::consts::OS)).collect()
}

/// How many people use Swoop, as everybody can see it on the download page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Users {
    pub today: u64,
    pub month: u64,
}

pub async fn run(core: Arc<Core>) {
    let mut checked = None;
    loop {
        let s = core.settings();
        let now = today();
        // Only after the user has seen what it does, and could turn it off.
        if let (true, true, Some(repo)) = (s.be_counted, s.count_notice_seen, REPO.filter(|r| !r.is_empty())) {
            // The day comes first. Without a connection that fails, and then it is tried again later.
            let files = report(now, s.last_counted);
            for (i, file) in files.iter().enumerate() {
                let url = format!("https://github.com/{repo}/releases/download/counter/{file}");
                let sent = core.engine.http.client.get(url).send().await.is_ok_and(|r| r.status().is_success());
                if i == 0 && !sent {
                    break;
                }
                // Right after the first one, so that ending Swoop now cannot count this day twice.
                if i == 0 {
                    core.change(|s: &mut Settings| s.last_counted = Some(now));
                }
            }
        }
        if checked != Some(now) {
            checked = Some(now);
            if let Some((version, page)) = newest(&core).await {
                *core.update.lock().unwrap() = Some((version, page));
                core.repaint();
            }
        }
        if let Some(u) = users(&core).await {
            *core.users.lock().unwrap() = Some(u);
            core.repaint();
        }
        tokio::time::sleep(Duration::from_secs(1800)).await;
    }
}

async fn users(core: &Core) -> Option<Users> {
    let repo = REPO.filter(|r| !r.is_empty())?;
    let get = core.engine.http.client.get(format!("https://raw.githubusercontent.com/{repo}/stats/stats.json"));
    read_users(&get.send().await.ok()?.error_for_status().ok()?.json().await.ok()?)
}

fn read_users(v: &serde_json::Value) -> Option<Users> {
    let n = |period: &str| v["active"][period]["users"].as_u64();
    Some(Users { today: n("day")?, month: n("month")? })
}

async fn newest(core: &Core) -> Option<(String, String)> {
    let repo = REPO.filter(|r| !r.is_empty())?;
    let get = core.engine.http.client.get(format!("https://api.github.com/repos/{repo}/releases/latest"));
    let v: serde_json::Value = get.send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_string();
    let parts = |v: &str| -> Vec<u32> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    (parts(&version) > parts(VERSION)).then(|| (version, format!("https://github.com/{repo}/releases/latest")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_period_is_reported_once() {
        let d = 20_800; // a Sunday, 2026-12-13
        assert_eq!(day(d * 86_400), "2026-12-13");
        let periods = |today, last| report(today, last).iter().map(|f| f.split('-').next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(periods(d, None), ["day", "week", "month", "new"]);
        assert!(periods(d, Some(d)).is_empty());
        assert_eq!(periods(d, Some(d - 1)), ["day"]);
        assert_eq!(periods(d + 1, Some(d)), ["day", "week"]);
        assert_eq!(periods(d, Some(d - 20)), ["day", "week", "month"]);
    }

    #[test]
    fn numbers_are_read() {
        let v = serde_json::json!({"active": {"day": {"users": 3}, "month": {"users": 40}}});
        assert_eq!(read_users(&v), Some(Users { today: 3, month: 40 }));
        assert_eq!(read_users(&serde_json::json!({})), None);
    }
}
