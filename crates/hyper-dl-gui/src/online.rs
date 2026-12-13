//! The two things Swoop asks the internet on its own account, both at most once a day: whether there is a new
//! version, and, if the user agrees, to be counted.
//!
//! Counting works without any identifier. A copy says "first time today", and also "first time this week" and
//! "first time this month" when that is so. Adding these up gives daily, weekly and monthly users, and nobody
//! can tell which reports came from the same computer.

use crate::{core::Core, settings::Settings};
use hyper_dl::util::day;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Where to count, set when building. Without it nothing is ever sent.
const STATS: Option<&str> = option_env!("SWOOP_STATS_URL");
/// "owner/name" on GitHub, set when building.
const REPO: Option<&str> = option_env!("SWOOP_REPO");
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn counts() -> bool {
    STATS.is_some_and(|u| !u.is_empty())
}

fn today() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64 / 86_400)
}

/// What to report on a day, given the day of the last report. `None` if there is nothing new to say.
fn report(today: i64, last: Option<i64>) -> Option<String> {
    let date = |d: i64| day(d * 86_400);
    // Day 0 was a Thursday, and weeks start on Monday.
    let week = |d: i64| (d + 3).div_euclid(7);
    let new = |same: fn(i64, i64, &dyn Fn(i64) -> i64) -> bool| last.is_none_or(|l| !same(l, today, &week));
    if last.is_some_and(|l| l >= today) {
        return None;
    }
    let first_this_week = new(|a, b, w| w(a) == w(b));
    let first_this_month = last.is_none_or(|l| date(l)[..7] != date(today)[..7]);
    Some(format!(
        "v={VERSION}&os={}&week={}&month={}&new={}",
        std::env::consts::OS,
        first_this_week as u8,
        first_this_month as u8,
        last.is_none() as u8
    ))
}

pub async fn run(core: Arc<Core>) {
    let mut checked = None;
    loop {
        let s = core.settings();
        let now = today();
        // Only after the user has seen what it does, and could turn it off.
        if let (true, true, Some(url)) = (s.be_counted, s.count_notice_seen, STATS.filter(|u| !u.is_empty())) {
            if let Some(q) = report(now, s.last_counted) {
                let sent = core.engine.http.client.post(format!("{url}/ping?{q}")).send().await;
                if sent.is_ok_and(|r| r.status().is_success()) {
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
        tokio::time::sleep(Duration::from_secs(1800)).await;
    }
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
        let flags = |last| report(d, last).map(|q| q.split_once("&week=").unwrap().1.to_string());
        assert_eq!(flags(None).unwrap(), "1&month=1&new=1");
        assert_eq!(flags(Some(d)), None);
        assert_eq!(flags(Some(d - 1)).unwrap(), "0&month=0&new=0");
        assert_eq!(flags(Some(d - 7)).unwrap(), "1&month=0&new=0");
        assert_eq!(flags(Some(d - 20)).unwrap(), "1&month=1&new=0");
    }

    #[test]
    fn nothing_in_a_report_tells_who_it_is() {
        let q = report(20_800, None).unwrap();
        let keys: Vec<&str> = q.split('&').map(|p| p.split('=').next().unwrap()).collect();
        assert_eq!(keys, ["v", "os", "week", "month", "new"]);
    }
}
