//! The download queue. The window and the wheel both only look at this and tell it what to do, so
//! downloads keep running while the window is hidden.

use crate::{
    helpers::Helpers,
    history::{self, Past},
    settings::{Quality, Settings},
    win,
};
use eframe::egui;
use hyper_dl::{fetch_entry, place, Control, Engine, Entry, Extras, FetchOptions, Limiter, Place, Progress, Reporter, Resolved};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::{Notify, Semaphore},
    task::AbortHandle,
};

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    LookingUp,
    Waiting,
    Downloading,
    Finishing,
    Done(PathBuf),
    Failed(String),
    Cancelled,
}

impl State {
    pub fn is_over(&self) -> bool {
        matches!(self, State::Done(_) | State::Failed(_) | State::Cancelled)
    }
}

/// What is needed to start a job over.
#[derive(Clone)]
struct Plan {
    entry: Entry,
    place: Place,
    opts: FetchOptions,
    /// Part of a list: waits for its turn.
    queued: bool,
}

pub struct Job {
    pub id: u64,
    pub url: String,
    pub quality: Quality,
    pub from_wheel: bool,
    title: Mutex<String>,
    thumb: Mutex<Option<String>>,
    state: Mutex<State>,
    note: Mutex<String>,
    done: AtomicU64,
    total: AtomicU64,
    speed: AtomicU64,
    meter: Mutex<(Instant, u64)>,
    plan: Mutex<Option<Plan>>,
    task: Mutex<Option<AbortHandle>>,
    control: Mutex<Arc<Control>>,
    pub ended: Mutex<Option<Instant>>,
    /// The user does not want to see this one in the corner of the screen.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub hidden: AtomicBool,
}

impl Job {
    pub fn title(&self) -> String {
        self.title.lock().unwrap().clone()
    }
    pub fn thumb(&self) -> Option<String> {
        self.thumb.lock().unwrap().clone()
    }
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }
    pub fn note(&self) -> String {
        self.note.lock().unwrap().clone()
    }
    pub fn bytes(&self) -> (u64, u64) {
        (self.done.load(Relaxed), self.total.load(Relaxed))
    }
    pub fn speed(&self) -> u64 {
        self.speed.load(Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.control.lock().unwrap().is_paused()
    }
    pub fn can_pause(&self) -> bool {
        self.control.lock().unwrap().can_pause()
    }
    pub fn pause(&self, on: bool) {
        self.control.lock().unwrap().set_paused(on);
        self.speed.store(0, Relaxed);
    }

    pub fn fraction(&self) -> f32 {
        match (self.state(), self.bytes()) {
            (State::Done(_) | State::Finishing, _) => 1.0,
            (_, (_, 0)) => 0.0,
            (_, (d, t)) => (d as f32 / t as f32).min(1.0),
        }
    }

    fn set(&self, s: State) {
        if s.is_over() {
            *self.ended.lock().unwrap() = Some(Instant::now());
        }
        *self.state.lock().unwrap() = s;
    }

    fn reset_progress(&self) {
        self.done.store(0, Relaxed);
        self.total.store(0, Relaxed);
        self.speed.store(0, Relaxed);
        *self.meter.lock().unwrap() = (Instant::now(), 0);
    }

    /// Update the speed, smoothed over about a second.
    fn measure(&self) {
        let mut m = self.meter.lock().unwrap();
        let (dt, done) = (m.0.elapsed().as_secs_f64(), self.done.load(Relaxed));
        if dt < 0.2 {
            return;
        }
        let now = done.saturating_sub(m.1) as f64 / dt;
        let old = self.speed.load(Relaxed) as f64;
        self.speed.store(if old == 0.0 { now } else { old * 0.7 + now * 0.3 } as u64, Relaxed);
        *m = (Instant::now(), done);
    }
}

/// One stream's share of a job's progress.
struct Share {
    job: Arc<Job>,
    total: AtomicU64,
}

impl Progress for Share {
    fn set_total(&self, total: Option<u64>) {
        let new = total.unwrap_or(0);
        let old = self.total.swap(new, Relaxed);
        self.job.total.fetch_add(new.wrapping_sub(old), Relaxed); // wraps back for a lower estimate
    }
    fn advance(&self, bytes: u64) {
        self.job.done.fetch_add(bytes, Relaxed);
    }
}

struct JobReporter(Arc<Job>);

impl Reporter for JobReporter {
    fn stream_progress(&self, _: &str) -> Arc<dyn Progress> {
        self.0.set(State::Downloading);
        Arc::new(Share { job: self.0.clone(), total: AtomicU64::new(0) })
    }
    fn finishing(&self) {
        self.0.set(State::Finishing);
    }
    fn info(&self, msg: &str) {
        *self.0.note.lock().unwrap() = msg.into();
    }
}

#[derive(Clone)]
pub enum Thumb {
    Loading,
    Ready(Arc<image::RgbaImage>),
    Missing,
}

pub struct Core {
    pub engine: Engine,
    pub settings: Mutex<Settings>,
    /// Why the hotkey does not work, if it does not.
    pub hotkey_problem: Mutex<Option<String>>,
    /// A newer version and the page to get it from.
    pub update: Mutex<Option<(String, String)>>,
    /// How many people use Swoop, once that is known.
    pub users: Mutex<Option<crate::online::Users>>,
    /// A link the window should open.
    pub inbox: Mutex<Option<String>>,
    helpers: Mutex<Helpers>,
    /// Told when the user does not want to wait for the next try to get the helpers.
    pub try_helpers: Notify,
    rt: Handle,
    jobs: Mutex<Vec<Arc<Job>>>,
    next_id: AtomicU64,
    gate: Mutex<Arc<Semaphore>>,
    thumbs: Mutex<HashMap<String, Thumb>>,
    limit: Arc<Limiter>,
    window: Mutex<Option<egui::Context>>,
}

impl Core {
    pub fn new(rt: Handle, settings: Settings) -> hyper_dl::Result<Arc<Self>> {
        let _enter = rt.enter();
        let engine = Engine::new(false)?;
        if let Some(p) = settings.cookies.clone().or_else(hyper_dl::cookies::find_file) {
            let _ = engine.use_cookies(p);
        }
        let core = Arc::new(Core {
            engine,
            gate: Mutex::new(Arc::new(Semaphore::new(settings.at_once.max(1)))),
            settings: Mutex::new(settings),
            hotkey_problem: Mutex::default(),
            inbox: Mutex::default(),
            users: Mutex::default(),
            update: Mutex::default(),
            helpers: Mutex::new(Helpers::Ready),
            try_helpers: Notify::new(),
            rt: rt.clone(),
            jobs: Mutex::default(),
            next_id: AtomicU64::new(1),
            thumbs: Mutex::default(),
            limit: Arc::default(),
            window: Mutex::default(),
        });
        core.apply_limit();
        let client = core.engine.http.client.clone();
        rt.spawn(async move { hyper_dl::extractors::youtube::warm_up(&client).await });
        rt.spawn(tick(Arc::downgrade(&core)));
        Ok(core)
    }

    /// The window to keep up to date, or none while it is closed.
    pub fn attach_window(&self, ctx: Option<egui::Context>) {
        *self.window.lock().unwrap() = ctx;
    }

    pub fn spawn(&self, f: impl std::future::Future<Output = ()> + Send + 'static) {
        self.rt.spawn(f);
    }

    pub fn helpers(&self) -> Helpers {
        self.helpers.lock().unwrap().clone()
    }

    pub fn set_helpers(&self, h: Helpers) {
        *self.helpers.lock().unwrap() = h;
        self.repaint();
    }

    /// Wait while the helpers are being downloaded, or until this one is there. True if that was so.
    async fn wait_for_helpers(&self, only: Option<&str>) -> bool {
        let mut waited = false;
        while matches!(self.helpers(), Helpers::Getting(name, _) if only.is_none_or(|o| o == name)) {
            waited = true;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        waited
    }

    /// Links that only yt-dlp opens may have to wait until it is there.
    async fn resolve(&self, url: &str) -> Result<Arc<Resolved>, String> {
        let first = self.engine.resolve(url).await;
        if first.is_err() && self.wait_for_helpers(None).await {
            return self.engine.resolve(url).await.map_err(|e| e.to_string());
        }
        first.map_err(|e| e.to_string())
    }

    /// Put the finished downloads of earlier days back into the list.
    pub fn load_history(&self) {
        for p in history::load() {
            let j = self.new_job(&p.url, p.title, p.thumb, p.quality, false, None);
            j.done.store(p.size, Relaxed);
            j.total.store(p.size, Relaxed);
            *j.state.lock().unwrap() = State::Done(p.file);
        }
    }

    fn save_history(&self) {
        let past = |j: &Arc<Job>| match j.state() {
            State::Done(file) => {
                Some(Past { url: j.url.clone(), title: j.title(), thumb: j.thumb(), quality: j.quality, file, size: j.bytes().0 })
            }
            _ => None,
        };
        let all: Vec<Past> = self.jobs.lock().unwrap().iter().filter_map(past).collect();
        history::save(&all);
    }

    fn apply_limit(&self) {
        self.limit.set((self.settings().speed_limit.max(0.0) * 1e6) as u64);
    }

    pub fn repaint(&self) {
        if let Some(c) = &*self.window.lock().unwrap() {
            c.request_repaint();
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn change(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.lock().unwrap();
        let at_once = s.at_once;
        f(&mut s);
        if s.at_once != at_once {
            *self.gate.lock().unwrap() = Arc::new(Semaphore::new(s.at_once.max(1)));
        }
        if let Err(e) = s.save() {
            eprintln!("could not save the settings: {e}");
        }
        drop(s);
        self.apply_limit();
    }

    /// Newest first.
    pub fn jobs(&self) -> Vec<Arc<Job>> {
        self.jobs.lock().unwrap().iter().rev().cloned().collect()
    }

    /// Look a link up in the background and hand over the result.
    pub fn look_up(self: &Arc<Self>, url: String, then: impl FnOnce(Result<Arc<Resolved>, String>) + Send + 'static) {
        let me = self.clone();
        self.rt.spawn(async move {
            then(me.resolve(&url).await);
            me.repaint();
        });
    }

    /// Open connections now, because a link is about to be looked up.
    #[cfg(windows)]
    pub fn warm_up(&self) {
        let engine = self.engine.clone();
        self.rt.spawn(async move { engine.warm_up().await });
    }

    /// Say whether there is a video behind a link.
    #[cfg(windows)]
    pub fn check(&self, url: String, then: impl FnOnce(bool) + Send + 'static) {
        let engine = self.engine.clone();
        self.rt.spawn(async move { then(engine.has_video(&url).await) });
    }

    /// The user is about to choose this, so get everything ready for it.
    #[cfg(windows)]
    pub fn prepare(&self, r: &Resolved, quality: Quality) {
        if let [entry] = &r.entries[..] {
            let (engine, entry, opts) = (self.engine.clone(), entry.clone(), self.settings().options(quality));
            self.rt.spawn(async move { hyper_dl::prepare(&engine, &entry, &opts).await });
        }
    }

    fn new_job(&self, url: &str, title: String, thumb: Option<String>, quality: Quality, from_wheel: bool, plan: Option<Plan>) -> Arc<Job> {
        let job = Arc::new(Job {
            id: self.next_id.fetch_add(1, Relaxed),
            url: url.into(),
            quality,
            from_wheel,
            title: Mutex::new(title),
            thumb: Mutex::new(thumb),
            state: Mutex::new(if plan.is_some() { State::Waiting } else { State::LookingUp }),
            note: Mutex::default(),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            speed: AtomicU64::new(0),
            meter: Mutex::new((Instant::now(), 0)),
            plan: Mutex::new(plan),
            task: Mutex::default(),
            control: Mutex::default(),
            ended: Mutex::default(),
            hidden: AtomicBool::new(false),
        });
        self.jobs.lock().unwrap().push(job.clone());
        job
    }

    /// Download everything behind a link, which may not be looked up yet.
    pub fn download(self: &Arc<Self>, url: &str, quality: Quality, from_wheel: bool) {
        let job = self.new_job(url, url.into(), None, quality, from_wheel, None);
        self.begin(job);
    }

    fn begin(self: &Arc<Self>, job: Arc<Job>) {
        let (me, j) = (self.clone(), job.clone());
        let task = self.rt.spawn(async move {
            match me.resolve(&j.url).await {
                Err(e) => j.set(State::Failed(e)),
                Ok(r) if r.entries.len() == 1 && !r.list => {
                    let plan = me.plan(&r, 0, j.quality);
                    *j.title.lock().unwrap() = plan.entry.title.clone();
                    *j.thumb.lock().unwrap() = plan.entry.thumb.clone();
                    *j.plan.lock().unwrap() = Some(plan.clone());
                    me.run(&j, plan).await;
                }
                Ok(r) => {
                    me.jobs.lock().unwrap().retain(|x| x.id != j.id);
                    me.download_some(&r, 0..r.entries.len(), j.quality, j.from_wheel);
                }
            }
            me.repaint();
        });
        *job.task.lock().unwrap() = Some(task.abort_handle());
        self.repaint();
    }

    fn plan(&self, r: &Resolved, i: usize, quality: Quality) -> Plan {
        let many = r.entries.len() > 1;
        let s = self.settings();
        let opts = if many { s.options(quality).for_many() } else { s.options(quality) };
        Plan { entry: r.entries[i].clone(), place: place(r, i, &opts.output_dir), opts, queued: many }
    }

    /// Download these entries of something that was looked up already.
    pub fn download_some(self: &Arc<Self>, r: &Resolved, which: impl IntoIterator<Item = usize>, quality: Quality, from_wheel: bool) {
        let plans: Vec<Plan> = which.into_iter().map(|i| self.plan(r, i, quality)).collect();
        // The queue shows the newest first, so adding from the end shows a list in its own order.
        let add = |p: Plan| {
            let e = p.entry.clone();
            (self.new_job(&e.url, e.title, e.thumb, quality, from_wheel, Some(p.clone())), p)
        };
        let jobs: Vec<_> = plans.into_iter().rev().map(add).collect();
        for (job, plan) in jobs.into_iter().rev() {
            self.start(job, plan);
        }
        self.repaint();
    }

    /// Download a single video with wishes of its own.
    pub fn download_one(self: &Arc<Self>, r: &Resolved, quality: Quality, folder: PathBuf, extras: Extras) {
        let mut plan = self.plan(r, 0, quality);
        plan.place.dir = folder;
        let e = plan.entry.clone();
        let title = extras.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or(e.title);
        plan.opts.extras = extras;
        let job = self.new_job(&e.url, title, e.thumb, quality, false, Some(plan.clone()));
        self.start(job, plan);
        self.repaint();
    }

    fn start(self: &Arc<Self>, job: Arc<Job>, plan: Plan) {
        let (me, j) = (self.clone(), job.clone());
        let task = self.rt.spawn(async move {
            me.run(&j, plan).await;
            me.repaint();
        });
        *job.task.lock().unwrap() = Some(task.abort_handle());
    }

    async fn run(&self, job: &Arc<Job>, plan: Plan) {
        let gate = self.gate.lock().unwrap().clone();
        let _turn = if plan.queued { gate.acquire().await.ok() } else { None };
        job.reset_progress();
        // ffmpeg comes first, and a video that was found can do without the other.
        self.wait_for_helpers(Some("ffmpeg")).await;
        job.set(State::LookingUp);
        let mut opts = plan.opts.clone();
        opts.download.control = job.control.lock().unwrap().clone();
        opts.download.limit = self.limit.clone();
        let r = fetch_entry(&self.engine, &plan.entry, &plan.place, &opts, &JobReporter(job.clone())).await;
        job.set(match r {
            Ok(p) => {
                // What was downloaded and what came out of it can differ, after a conversion for example.
                job.done.store(p.metadata().map_or(0, |m| m.len()), Relaxed);
                State::Done(p)
            }
            Err(e) => State::Failed(e.to_string()),
        });
        if matches!(job.state(), State::Done(_)) {
            self.save_history();
        }
    }

    pub fn cancel(&self, job: &Job) {
        if let Some(t) = job.task.lock().unwrap().take() {
            t.abort();
        }
        if !job.state().is_over() {
            job.set(State::Cancelled);
        }
    }

    pub fn retry(self: &Arc<Self>, job: &Arc<Job>) {
        *job.ended.lock().unwrap() = None;
        job.note.lock().unwrap().clear();
        *job.control.lock().unwrap() = Arc::default();
        let plan = job.plan.lock().unwrap().clone();
        match plan {
            Some(plan) => {
                job.set(State::Waiting);
                self.start(job.clone(), plan);
            }
            None => {
                job.set(State::LookingUp);
                self.begin(job.clone());
            }
        }
    }

    pub fn remove(&self, job: &Job) {
        self.cancel(job);
        self.jobs.lock().unwrap().retain(|j| j.id != job.id);
        self.save_history();
    }

    /// Delete the file as well. It goes to the recycle bin.
    pub fn delete(&self, job: &Job) {
        match job.state() {
            State::Done(p) if !win::recycle(&p) => {}
            _ => self.remove(job),
        }
    }

    pub fn pause_all(&self, on: bool) {
        self.jobs().iter().filter(|j| !j.state().is_over()).for_each(|j| j.pause(on));
    }

    pub fn clear_finished(&self) {
        self.jobs.lock().unwrap().retain(|j| !j.state().is_over());
        self.save_history();
    }

    /// Drop finished downloads whose file was deleted, moved or renamed. True if there were any.
    fn forget_deleted(&self) -> bool {
        let gone: Vec<u64> = self.jobs().iter().filter(|j| matches!(j.state(), State::Done(p) if !p.exists())).map(|j| j.id).collect();
        if gone.is_empty() {
            return false;
        }
        self.jobs.lock().unwrap().retain(|j| !gone.contains(&j.id));
        self.save_history();
        true
    }

    pub fn cancel_all(&self) {
        for j in self.jobs() {
            self.cancel(&j);
        }
    }

    /// A small picture from the web. The first call starts loading it.
    pub fn thumb(self: &Arc<Self>, url: &str) -> Thumb {
        let mut all = self.thumbs.lock().unwrap();
        if let Some(t) = all.get(url) {
            return t.clone();
        }
        if all.len() > 100 {
            all.clear(); // long playlists; the visible ones load again
        }
        all.insert(url.into(), Thumb::Loading);
        drop(all);
        let (me, url) = (self.clone(), url.to_string());
        self.rt.spawn(async move {
            let t = load(&me.engine, &url).await.map_or(Thumb::Missing, |i| Thumb::Ready(Arc::new(i)));
            me.thumbs.lock().unwrap().insert(url, t);
            me.repaint();
        });
        Thumb::Loading
    }

    /// The window has its own copy now.
    pub fn drop_thumb(&self, url: &str) {
        self.thumbs.lock().unwrap().remove(url);
    }
}

async fn load(engine: &Engine, url: &str) -> Option<image::RgbaImage> {
    let resp = engine.http.client.get(url).send().await.ok()?.error_for_status().ok()?;
    let bytes = resp.bytes().await.ok()?;
    let decode = move || Some(image::load_from_memory(&bytes).ok()?.thumbnail(400, 400).to_rgba8());
    tokio::task::spawn_blocking(decode).await.ok()?
}

/// Keeps speeds and the window fresh while something is running.
async fn tick(core: std::sync::Weak<Core>) {
    let mut turn = 0u32;
    let mut every = tokio::time::interval(Duration::from_millis(250));
    loop {
        every.tick().await;
        let Some(core) = core.upgrade() else { return };
        let mut busy = false;
        for j in core.jobs.lock().unwrap().iter() {
            if !j.state.lock().unwrap().is_over() {
                if j.is_paused() {
                    j.speed.store(0, Relaxed);
                } else {
                    j.measure();
                }
                busy = true;
            }
        }
        turn += 1;
        if busy || (turn % 4 == 0 && core.forget_deleted()) {
            core.repaint();
        }
    }
}

pub fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..=999_999 => format!("{:.0} KB", b / 1e3),
        1_000_000..=99_999_999 => format!("{:.1} MB", b / 1e6),
        100_000_000..=999_999_999 => format!("{:.0} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

pub fn time_text(seconds: f64) -> String {
    let s = seconds.round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keeps away from the real settings and history.
    fn core(rt: &tokio::runtime::Runtime) -> Arc<Core> {
        std::env::set_var("SWOOP_SETTINGS", std::env::temp_dir().join(format!("swoop-test-{}", std::process::id())).join("settings.json"));
        Core::new(rt.handle().clone(), Settings::default()).unwrap()
    }

    #[test]
    fn sizes_and_times_read_well() {
        assert_eq!([size_text(79_796), size_text(30_037_305), size_text(282_209_171), size_text(1_420_000_000)], ["80 KB", "30.0 MB", "282 MB", "1.42 GB"]);
        assert_eq!([time_text(213.0), time_text(3723.4)], ["3:33", "1:02:03"]);
    }

    #[test]
    fn deleted_files_leave_the_list() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let core = core(&rt);
        let file = std::env::temp_dir().join(format!("swoop-file-{}", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        core.new_job("u", "t".into(), None, Quality::Best, false, None).set(State::Done(file.clone()));
        core.new_job("u", "t".into(), None, Quality::Best, false, None).set(State::Failed("x".into()));
        assert!(!core.forget_deleted());
        std::fs::remove_file(file).unwrap();
        assert!(core.forget_deleted());
        assert_eq!(core.jobs().iter().map(|j| j.state()).collect::<Vec<_>>(), [State::Failed("x".into())]);
    }

    #[test]
    fn a_corrected_total_does_not_add_up() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let core = core(&rt);
        let job = core.new_job("u", "t".into(), None, Quality::Best, false, None);
        let (a, b) = (Share { job: job.clone(), total: AtomicU64::new(0) }, Share { job: job.clone(), total: AtomicU64::new(0) });
        a.set_total(Some(100));
        b.set_total(Some(50));
        a.set_total(Some(80));
        b.advance(65);
        assert_eq!(job.bytes(), (65, 130));
        assert_eq!(job.fraction(), 0.5);
    }
}
