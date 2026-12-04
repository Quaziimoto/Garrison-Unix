// SPDX-License-Identifier: GPL-3.0-or-later
//! The caretaker's background task: it watches Garrix's state, turns what got worse
//! into incidents, looks into them one at a time, checks the model's health, and writes
//! the daily summary. Nothing here holds a Hub lock across an `.await`, and the
//! investigation runs in its own task so this loop never waits on the model.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::{JoinError, JoinHandle};
use tokio::time::{Instant, MissedTickBehavior};

use crate::caretaker::investigate::{Conclusion, TurnGate, investigate};
use crate::caretaker::model::Model;
use crate::caretaker::prompt::{incident_brief, incident_system};
use crate::caretaker::queue::Queue;
use crate::caretaker::records::{ActionMode, Outcome, recap_text};
use crate::caretaker::scripted::{AnyModel, model_for};
use crate::caretaker::toolbox::{HubToolbox, Toolbox, is_fix_tool, schemas};
use crate::caretaker::triggers::Watch;
use crate::caretaker::verify::{VERIFY_SECS, checks, settle, verify};
use crate::hub::{DAILY_KEY, Hub};
use crate::state::{Status, now_unix};

/// After the runner starts, this long only learns what is normal; nothing triggers.
pub const SETTLE_SECS: u64 = 120;

/// How often the runner looks, besides whenever the state changes.
const TICK: Duration = Duration::from_secs(2);

/// The health check gives up after this long.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// The meta key of the local date the last daily summary was written for.
const DAILY_DATE_KEY: &str = "caretaker_daily_date";

/// The diagnosis when the investigation's task itself failed.
const CRASHED: &str = "the investigation stopped unexpectedly";

/// The model permit for one investigation turn, given only while no chat waits.
pub struct HubGate(pub Arc<Hub>);

impl TurnGate for HubGate {
    async fn turn_permit(&self) -> Box<dyn Send> {
        Box::new(self.0.background_permit().await)
    }
}

/// The running investigation. Dropping it (caretaker turned off, shutdown) stops it; the
/// runner's `interrupt_open` (when turned off, or at the next start) closes its incident.
struct Job {
    id: i64,
    handle: JoinHandle<Conclusion>,
    hub: Arc<Hub>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.handle.abort();
        self.hub.update(|s| {
            s.caretaker.investigating = None;
            s.caretaker.checking = false;
        });
    }
}

impl Job {
    /// Stops the job and waits until it has: the call it was making is dropped and
    /// writes its "cancelled" action, so a recap built after this lists it.
    async fn stop(mut self) {
        self.handle.abort();
        // cancelled, or it finished just now; either way the job is over
        let _ = (&mut self.handle).await;
        // dropping it clears `investigating` and `checking`
    }
}

/// Waits for the job to end; never, when there is none.
async fn finished(job: &mut Option<Job>) -> (i64, Result<Conclusion, JoinError>) {
    match job {
        Some(j) => {
            let r = (&mut j.handle).await;
            (j.id, r)
        }
        None => std::future::pending().await,
    }
}

/// Makes the model for one investigation.
type ModelFor<M> = Box<dyn Fn(&Hub) -> Arc<M> + Send + Sync>;

/// What the runner keeps while the caretaker is on.
struct Active {
    /// Until [`SETTLE_SECS`] after this, it only learns what is normal.
    started: Instant,
    watch: Watch,
    queue: Queue,
}

/// The background caretaker. Production uses [`Runner::new`]; tests inject a model and
/// a toolbox through [`Runner::with`].
pub struct Runner<M> {
    hub: Arc<Hub>,
    /// The model for one investigation, from the config it starts with.
    model: ModelFor<M>,
    /// A plain toolbox; the runner makes it log each call under its incident.
    tools: Box<dyn Fn() -> HubToolbox + Send + Sync>,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    local: Box<dyn Fn(u64) -> Option<LocalTime> + Send + Sync>,
    health_every: Option<Duration>,
}

impl Runner<AnyModel> {
    pub fn new(hub: Arc<Hub>) -> Runner<AnyModel> {
        let h = hub.clone();
        Runner::build(
            hub,
            Box::new(|hub: &Hub| Arc::new(model_for(hub))),
            Box::new(move || HubToolbox::for_hub(h.clone())),
        )
        .health_every(Duration::from_secs(60))
    }
}

impl<M: Model + Send + Sync + 'static> Runner<M> {
    /// No health checks unless [`Runner::health_every`] turns them on.
    pub fn with(
        hub: Arc<Hub>,
        model: Arc<M>,
        tools: impl Fn() -> HubToolbox + Send + Sync + 'static,
    ) -> Runner<M> {
        Runner::build(hub, Box::new(move |_| model.clone()), Box::new(tools))
    }

    fn build(
        hub: Arc<Hub>,
        model: ModelFor<M>,
        tools: Box<dyn Fn() -> HubToolbox + Send + Sync>,
    ) -> Runner<M> {
        Runner {
            hub,
            model,
            tools,
            clock: Box::new(now_unix),
            local: Box::new(local_time),
            health_every: None,
        }
    }

    /// Unix seconds; tests use one that follows tokio's paused time.
    pub fn clock(mut self, f: impl Fn() -> u64 + Send + Sync + 'static) -> Runner<M> {
        self.clock = Box::new(f);
        self
    }

    /// The local time of a unix time; tests set it.
    pub fn local_clock(
        mut self,
        f: impl Fn(u64) -> Option<LocalTime> + Send + Sync + 'static,
    ) -> Runner<M> {
        self.local = Box::new(f);
        self
    }

    pub fn health_every(mut self, every: Duration) -> Runner<M> {
        self.health_every = Some(every);
        self
    }

    /// Runs until dropped, across config reloads: it follows `[caretaker] enabled` itself,
    /// so a settings save never interrupts an investigation.
    pub async fn run(self) {
        let hub = self.hub.clone();
        // Some while enabled
        let mut on: Option<Active> = None;
        // whether the first look (startup's cleanup) has happened
        let mut first = true;
        let mut job: Option<Job> = None;
        // the local date the daily summary is known written for, so the store is read
        // only until it is
        let mut daily_done: Option<String> = None;
        // the state changed since the last look
        let mut changed = true;
        let mut changes = hub.subscribe();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut health = self.health_every.map(|every| {
            let mut i = tokio::time::interval(every);
            i.set_missed_tick_behavior(MissedTickBehavior::Delay);
            i
        });
        let http = reqwest::Client::builder()
            .timeout(HEALTH_TIMEOUT)
            .build()
            .expect("http client");

        loop {
            tokio::select! {
                _ = tick.tick() => {}
                r = changes.changed() => {
                    if r.is_err() {
                        return;
                    }
                    // looked at on the next tick, at most once per tick
                    changed = true;
                    continue;
                }
                (id, r) = finished(&mut job) => {
                    // dropping the job also clears `investigating`
                    job = None;
                    let c = r.unwrap_or_else(|e| {
                        tracing::error!("caretaker: investigation {id} failed: {e}");
                        Conclusion {
                            outcome: Outcome::NeedsYou,
                            diagnosis: CRASHED.into(),
                            recommendation: None,
                        }
                    });
                    self.close(id, &c);
                    if let Some(a) = on.as_mut() {
                        a.queue.finish(id, (self.clock)());
                    }
                    hub.refresh_caretaker();
                    continue;
                }
                _ = next_tick(&mut health) => {
                    // the model is busy during an investigation: keep the last answer
                    if on.is_some() && job.is_none() {
                        self.check_health(&http).await;
                    }
                    continue;
                }
            }
            let enabled = hub.config().caretaker.enabled;
            if first || enabled != on.is_some() {
                // startup, turned on or turned off: whatever was open will never finish
                first = false;
                if let Some(j) = job.take() {
                    j.stop().await;
                }
                self.interrupt();
                on = enabled.then(|| Active {
                    started: Instant::now(),
                    watch: Watch::baseline(&hub.snapshot()),
                    queue: Queue::new(),
                });
                changed = false;
            }
            let Some(a) = on.as_mut() else {
                continue;
            };
            let now = (self.clock)();
            self.daily(now, &mut daily_done);
            let settling = a.started.elapsed() < Duration::from_secs(SETTLE_SECS);
            let mut snap = None;
            if std::mem::take(&mut changed) {
                let s = hub.snapshot();
                if settling {
                    a.watch = Watch::baseline(&s);
                } else {
                    let triggers = a.watch.diff(&s);
                    if !triggers.is_empty() {
                        {
                            let mut st = hub.store();
                            for t in &triggers {
                                if let Err(e) = a.queue.push(t, now, &mut st) {
                                    tracing::error!("caretaker: could not record incident: {e}");
                                }
                            }
                        }
                        hub.refresh_caretaker();
                    }
                }
                snap = Some(s);
            }
            if !settling && job.is_none() && a.queue.open_count() > 0 {
                let snap = snap.unwrap_or_else(|| hub.snapshot());
                // while the model is offline, incidents wait in the queue (which still
                // merges and caps them) instead of each failing; the wall says so
                if snap.caretaker.model_ok != Some(false) {
                    job = self.start_next(&mut a.queue, now, &snap);
                }
            }
        }
    }

    /// Closes every queued or running incident and shows the wall the result.
    fn interrupt(&self) {
        match self.hub.store().interrupt_open((self.clock)()) {
            Ok(0) => {}
            Ok(n) => tracing::info!("caretaker: closed {n} unfinished incidents"),
            Err(e) => tracing::error!("caretaker: could not close unfinished incidents: {e}"),
        }
        self.hub.update(|s| {
            s.caretaker.investigating = None;
            s.caretaker.checking = false;
        });
        self.hub.refresh_caretaker();
    }

    /// Starts the next ready incident, or closes it at once when its host is down.
    fn start_next(&self, queue: &mut Queue, now: u64, snap: &crate::state::State) -> Option<Job> {
        let hub = &self.hub;
        while let Some((id, host)) = queue.next_ready(now) {
            let inc = {
                let mut st = hub.store();
                match st.start_incident(id, now) {
                    Ok(true) => st.incident(id).ok().flatten(),
                    Ok(false) => None,
                    Err(e) => {
                        tracing::error!("caretaker: could not start incident {id}: {e}");
                        None
                    }
                }
            };
            let Some(inc) = inc else {
                // closed elsewhere, or the store failed: nothing to run
                queue.finish(id, now);
                continue;
            };
            let down = snap
                .hosts
                .iter()
                .any(|h| h.name == host && h.status == Status::Down);
            if down {
                self.close(
                    id,
                    &Conclusion {
                        outcome: Outcome::NeedsYou,
                        diagnosis: format!(
                            "{host} is unreachable; nothing to look at until it answers"
                        ),
                        recommendation: None,
                    },
                );
                queue.finish(id, now);
                hub.refresh_caretaker();
                continue;
            }
            let cfg = hub.config();
            let fixes = cfg.caretaker.fixes;
            let system = incident_system(&cfg, now, fixes);
            let brief = incident_brief(&inc, snap, &snap.errors.active);
            let tool_schemas = schemas(&cfg);
            let tools = (self.tools)().logging(ActionMode::Auto, Some(id));
            let gate = HubGate(hub.clone());
            let model = (self.model)(hub);
            let (steps, minutes) = (cfg.caretaker.max_steps, cfg.caretaker.max_minutes);
            let job_hub = hub.clone();
            let handle = tokio::spawn(async move {
                let c = investigate(
                    &*model,
                    &tools,
                    &gate,
                    &tool_schemas,
                    system,
                    brief,
                    steps,
                    minutes,
                )
                .await;
                check_fixes(&job_hub, &tools, id, c).await
            });
            tracing::info!("caretaker: looking into incident {id} on {host}");
            hub.update(|s| s.caretaker.investigating = Some(host));
            hub.refresh_caretaker();
            return Some(Job {
                id,
                handle,
                hub: hub.clone(),
            });
        }
        None
    }

    /// Closes the incident with its recap; one closed meanwhile (by a restart) is kept.
    fn close(&self, id: i64, c: &Conclusion) {
        let now = (self.clock)();
        let mut st = self.hub.store();
        let inc = match st.incident(id) {
            Ok(Some(i)) => i,
            Ok(None) => return,
            Err(e) => {
                tracing::error!("caretaker: could not read incident {id}: {e}");
                return;
            }
        };
        let actions = st.actions_for(id).unwrap_or_default();
        let mut done = inc;
        done.outcome = Some(c.outcome);
        done.diagnosis = Some(c.diagnosis.clone());
        done.recommendation = c.recommendation.clone();
        let recap = recap_text(&done, &actions);
        match st.close_incident(
            id,
            now,
            c.outcome,
            &c.diagnosis,
            c.recommendation.as_deref(),
            &recap,
        ) {
            Ok(true) => {}
            Ok(false) => tracing::info!("caretaker: incident {id} was already closed"),
            Err(e) => tracing::error!("caretaker: could not close incident {id}: {e}"),
        }
    }

    /// Asks the model service if it is up; the wall changes only when the answer does.
    async fn check_health(&self, http: &reqwest::Client) {
        if self.hub.snapshot().demo {
            // the script is always there
            if self.hub.snapshot().caretaker.model_ok != Some(true) {
                self.hub.update(|s| s.caretaker.model_ok = Some(true));
            }
            return;
        }
        let url = format!(
            "{}/health",
            self.hub.config().caretaker.model_url.trim_end_matches('/')
        );
        let ok = matches!(http.get(url).send().await, Ok(r) if r.status().is_success());
        if self.hub.snapshot().caretaker.model_ok != Some(ok) {
            self.hub.update(|s| s.caretaker.model_ok = Some(ok));
        }
    }

    /// Writes the daily summary once per local date: on the first look at or after
    /// `daily_recap`, so a minute missed (Garrix down, a slow tick) never loses the day.
    fn daily(&self, now: u64, done: &mut Option<String>) {
        let Some(at) = self.hub.config().caretaker.daily_recap_hm() else {
            return;
        };
        let Some(local) = (self.local)(now) else {
            return;
        };
        if daily_due(local, at, done.as_deref()).is_none() {
            return;
        }
        let wrote = {
            let mut st = self.hub.store();
            let last = st.meta(DAILY_DATE_KEY).ok().flatten();
            let Some(date) = daily_due(local, at, last.as_deref()) else {
                *done = last;
                return;
            };
            let counts = st
                .outcome_counts(now.saturating_sub(86400))
                .unwrap_or_default();
            let waiting = st
                .waiting_on_owner(now.saturating_sub(7 * 86400))
                .map(|w| w.len())
                .unwrap_or(0);
            st.set_meta(DAILY_KEY, &daily_text(&counts, waiting))
                .and_then(|()| st.set_meta(DAILY_DATE_KEY, &date))
                .map(|()| date)
        };
        match wrote {
            Ok(date) => {
                *done = Some(date);
                self.hub.refresh_caretaker();
            }
            Err(e) => tracing::error!("caretaker: could not write the daily summary: {e}"),
        }
    }
}

/// After the investigation: when a fix succeeded, waits [`VERIFY_SECS`] and reads
/// again what it changed and what triggered the incident, then settles the conclusion. The wait holds no model permit
/// and no lock, and runs inside the job, so turning the caretaker off stops it too.
/// Checks are reads: they run even if fixes were turned off meanwhile.
async fn check_fixes(hub: &Hub, tools: &impl Toolbox, id: i64, c: Conclusion) -> Conclusion {
    let (actions, triggers) = {
        let st = hub.store();
        let actions = st.actions_for(id).unwrap_or_else(|e| {
            // when Garrix cannot tell a fix succeeded, it does not say fixed
            tracing::error!("caretaker: could not read the actions of incident {id}: {e}");
            Vec::new()
        });
        let triggers = match st.incident(id) {
            Ok(Some(inc)) => inc.triggers,
            Ok(None) => Vec::new(),
            Err(e) => {
                tracing::error!("caretaker: could not read incident {id}: {e}");
                Vec::new()
            }
        };
        (actions, triggers)
    };
    let any_fix_ok = actions.iter().any(|a| a.ok && is_fix_tool(&a.tool));
    let verified = if any_fix_ok {
        let checks = checks(&actions, &triggers, &hub.config());
        hub.update(|s| s.caretaker.checking = true);
        tokio::time::sleep(Duration::from_secs(VERIFY_SECS)).await;
        let r = verify(tools, &checks).await;
        hub.update(|s| s.caretaker.checking = false);
        Some(r)
    } else {
        None
    };
    settle(c, &actions, verified)
}

/// The next health check; never, when they are off.
async fn next_tick(i: &mut Option<tokio::time::Interval>) {
    match i {
        Some(i) => {
            i.tick().await;
        }
        None => std::future::pending().await,
    }
}

/// The caretaker's background task, started once by `collect::run`; it idles while off.
pub async fn follow_caretaker(hub: Arc<Hub>) {
    Runner::new(hub).run().await
}

/// The wall's daily summary line.
pub fn daily_text(counts: &BTreeMap<String, u64>, waiting: usize) -> String {
    let n = |k: Outcome| counts.get(k.as_str()).copied().unwrap_or(0);
    let (needs, rec, quiet, fixed) = (
        n(Outcome::NeedsYou),
        n(Outcome::Recommend),
        n(Outcome::NoAction),
        n(Outcome::Fixed),
    );
    let total = needs + rec + quiet + fixed;
    let mut out = if total == 0 {
        "Last 24 h: nothing came up.".to_string()
    } else {
        let mut parts = Vec::new();
        if needs > 0 {
            parts.push(format!("{needs} needs you"));
        }
        if fixed > 0 {
            parts.push(format!("{fixed} fixed"));
        }
        if rec > 0 {
            let s = if rec == 1 { "" } else { "s" };
            parts.push(format!("{rec} suggestion{s}"));
        }
        if quiet > 0 {
            parts.push(format!("{quiet} nothing to do"));
        }
        format!("Last 24 h: {total} looked at: {}.", parts.join(", "))
    };
    if waiting > 0 {
        out += &format!(" {waiting} still waiting on you.");
    }
    out
}

/// Local date and time of a unix time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl LocalTime {
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// The local time of `unix`, from the C library (it reads TZ and /etc/localtime).
pub fn local_time(unix: u64) -> Option<LocalTime> {
    let t = libc::time_t::try_from(unix).ok()?;
    // SAFETY: `tm` is plain data that localtime_r fills in; both pointers are valid for
    // the call, and localtime_r (unlike localtime) keeps no shared buffer.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some(LocalTime {
        year: tm.tm_year + 1900,
        month: u32::try_from(tm.tm_mon + 1).ok()?,
        day: u32::try_from(tm.tm_mday).ok()?,
        hour: u32::try_from(tm.tm_hour).ok()?,
        minute: u32::try_from(tm.tm_min).ok()?,
    })
}

/// The date to write the daily summary for, when it is due now: the time is at or
/// after `daily_recap` and today has none yet.
pub fn daily_due(now: LocalTime, at: (u32, u32), last: Option<&str>) -> Option<String> {
    if (now.hour, now.minute) < at {
        return None;
    }
    let date = now.date();
    (last != Some(date.as_str())).then_some(date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caretaker::investigate::NO_CONCLUSION;
    use crate::caretaker::model::{Message, ModelError, ToolCall, Turn};
    use crate::caretaker::records::{ActionMode, IncidentState, Outcome};
    use crate::caretaker::toolbox::OutpostCaller;
    use crate::caretaker::verify;
    use crate::checks::CheckResult;
    use crate::collect::tests::wait_for;
    use crate::config::{Config, Host};
    use crate::outpost::protocol::{Request, Response};
    use crate::remote::RunError;
    use serde_json::{Value, json};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use tokio::time::{Instant, sleep};

    struct FakeModel {
        script: Mutex<VecDeque<Turn>>,
        calls: Mutex<usize>,
        /// How long each turn takes.
        delay: Duration,
    }

    impl FakeModel {
        fn scripted(turns: Vec<Turn>) -> Arc<FakeModel> {
            FakeModel::slow(turns, Duration::ZERO)
        }
        fn slow(turns: Vec<Turn>, delay: Duration) -> Arc<FakeModel> {
            Arc::new(FakeModel {
                script: Mutex::new(turns.into()),
                calls: Mutex::new(0),
                delay,
            })
        }
        fn calls(&self) -> usize {
            *self.calls.lock().unwrap()
        }
    }

    impl Model for FakeModel {
        async fn turn(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _deadline: Instant,
            _on_text: &mut (dyn FnMut(&str) + Send),
        ) -> Result<Turn, ModelError> {
            *self.calls.lock().unwrap() += 1;
            sleep(self.delay).await;
            self.script
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| ModelError::Bad("the script ran out".into()))
        }
    }

    struct FakeCaller;

    impl OutpostCaller for FakeCaller {
        fn call<'a>(
            &'a self,
            _host: &'a Host,
            _cfg: &'a Config,
            _req: &'a Request,
        ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
            Box::pin(async { Ok(Response::data(json!({"lines": ["disk full"]}))) })
        }
    }

    fn call(id: &str, name: &str, args: Value) -> Turn {
        Turn {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.to_string(),
            }],
        }
    }

    fn config(model_url: &str) -> Config {
        toml::from_str(&format!(
            "[[host]]\nname = \"nas\"\noutpost = true\n\n[caretaker]\nenabled = true\nmodel_url = \"{model_url}\"\n"
        ))
        .unwrap()
    }

    /// A runner on paused time: its clock moves with tokio's.
    fn runner(hub: &Arc<Hub>, model: Arc<FakeModel>) -> Runner<FakeModel> {
        runner_with(hub, model, Arc::new(FakeCaller))
    }

    fn runner_with(
        hub: &Arc<Hub>,
        model: Arc<FakeModel>,
        caller: Arc<dyn OutpostCaller>,
    ) -> Runner<FakeModel> {
        let h = hub.clone();
        let (unix0, t0) = (now_unix(), Instant::now());
        Runner::with(hub.clone(), model, move || {
            HubToolbox::with_caller(h.clone(), caller.clone())
        })
        .clock(move || unix0 + t0.elapsed().as_secs())
    }

    fn check(name: &str, ok: bool) -> CheckResult {
        CheckResult {
            name: name.into(),
            ok,
            latency_ms: None,
            detail: (!ok).then(|| "refused".into()),
        }
    }

    fn warn(hub: &Hub) {
        hub.update(|s| {
            s.hosts[0].record_checks(vec![check("ping", true), check("tcp 22", false)], 1)
        });
    }

    fn down(hub: &Hub) {
        for _ in 0..hub.config().intervals.down_after {
            hub.update(|s| s.hosts[0].record_checks(vec![check("ping", false)], 1));
        }
    }

    fn incidents(hub: &Hub) -> Vec<crate::caretaker::records::Incident> {
        hub.store().incidents(0, 100).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn runner_investigates_a_new_problem() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::scripted(vec![
            call("c1", "logs", json!({"host": "nas"})),
            call(
                "c2",
                "conclude",
                json!({"outcome": "recommend", "diagnosis": "the journal fills /var",
                       "recommendation": "vacuum the journal"}),
            ),
        ]);
        let task = tokio::spawn(runner(&hub, model.clone()).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(&hub);
        sleep(Duration::from_secs(30)).await;
        let open = incidents(&hub);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].state, IncidentState::Queued, "still merging");
        assert_eq!(model.calls(), 0);
        sleep(Duration::from_secs(35)).await;
        let s = wait_for(&hub, "a waiting incident", |s| {
            !s.caretaker.waiting.is_empty()
        })
        .await;
        let line = &s.caretaker.waiting[0];
        assert!(line.line.starts_with("nas: suggestion — "), "{}", line.line);
        assert_eq!(line.outcome, "recommend");
        assert_eq!(s.caretaker.investigating, None);
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.id, line.id);
        assert_eq!(inc.outcome, Some(Outcome::Recommend));
        assert_eq!(inc.recommendation.as_deref(), Some("vacuum the journal"));
        assert!(inc.started_at.is_some());
        let recap = inc.recap.as_deref().unwrap();
        assert!(recap.contains("Checked: logs on nas"), "{recap}");
        let acts = hub.store().actions_for(inc.id).unwrap();
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].mode, ActionMode::Auto);
        assert_eq!(acts[0].incident, Some(inc.id));
        assert_eq!(acts[0].tool, "logs");
        assert_eq!(model.calls(), 2);
        task.abort();
    }

    fn conclude_recommend() -> Turn {
        call(
            "c9",
            "conclude",
            json!({"outcome": "recommend", "diagnosis": "the journal fills /var",
                   "recommendation": "vacuum the journal"}),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn settings_save_keeps_running_investigation() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::slow(vec![conclude_recommend()], Duration::from_secs(60));
        let task = tokio::spawn(runner(&hub, model.clone()).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(&hub);
        sleep(Duration::from_secs(63)).await;
        wait_for(&hub, "the investigation", |s| {
            s.caretaker.investigating.is_some()
        })
        .await;
        // a settings save that has nothing to do with the caretaker
        let mut cfg = (*hub.config()).clone();
        cfg.display.title = "Somewhere else".into();
        hub.set_config(cfg);
        sleep(Duration::from_secs(90)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.outcome, Some(Outcome::Recommend), "{inc:?}");
        assert_eq!(inc.diagnosis.as_deref(), Some("the journal fills /var"));
        assert_eq!(model.calls(), 1);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn turning_off_closes_open_incidents() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::slow(vec![conclude_recommend()], Duration::from_secs(60));
        let task = tokio::spawn(runner(&hub, model.clone()).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(&hub);
        sleep(Duration::from_secs(63)).await;
        wait_for(&hub, "the investigation", |s| {
            s.caretaker.investigating.is_some()
        })
        .await;
        let mut off = (*hub.config()).clone();
        off.caretaker.enabled = false;
        hub.set_config(off.clone());
        sleep(Duration::from_secs(5)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
        assert_eq!(
            inc.diagnosis.as_deref(),
            Some("not finished: Garrix restarted or its config changed")
        );
        let s = hub.snapshot().caretaker;
        assert_eq!(s.investigating, None);
        assert!(!s.enabled);
        // off: nothing new is looked into
        down(&hub);
        sleep(Duration::from_secs(300)).await;
        assert_eq!(incidents(&hub).len(), 1);
        // on again: a fresh settle and baseline, so the host that is already down is
        // not an incident
        off.caretaker.enabled = true;
        hub.set_config(off);
        sleep(Duration::from_secs(300)).await;
        assert_eq!(incidents(&hub).len(), 1);
        assert_eq!(model.calls(), 1);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn many_changes_in_one_tick_are_one_look() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::scripted(vec![conclude_recommend()]);
        let task = tokio::spawn(runner(&hub, model).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        // ok -> warn 50 times; each look at a warn after an ok would be a trigger
        for i in 0..100 {
            if i % 2 == 0 {
                warn(&hub);
            } else {
                hub.update(|s| {
                    s.hosts[0].record_checks(vec![check("ping", true), check("tcp 22", true)], 1)
                });
            }
            tokio::task::yield_now().await;
        }
        warn(&hub);
        sleep(Duration::from_secs(90)).await;
        let all = incidents(&hub);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].triggers.len(), 1, "{:?}", all[0].triggers);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_triggers_while_settling() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::scripted(vec![]);
        let task = tokio::spawn(runner(&hub, model.clone()).run());
        sleep(Duration::from_secs(30)).await;
        down(&hub);
        sleep(Duration::from_secs(300)).await;
        assert!(incidents(&hub).is_empty());
        assert_eq!(model.calls(), 0);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn host_down_skips_the_model() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::scripted(vec![]);
        let task = tokio::spawn(runner(&hub, model.clone()).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(&hub);
        sleep(Duration::from_secs(10)).await;
        down(&hub);
        sleep(Duration::from_secs(60)).await;
        let s = wait_for(&hub, "a waiting incident", |s| {
            !s.caretaker.waiting.is_empty()
        })
        .await;
        assert!(s.caretaker.waiting[0].line.starts_with("nas: needs you — "));
        let all = incidents(&hub);
        assert_eq!(all.len(), 1, "the down trigger merged");
        assert_eq!(all[0].triggers.len(), 2);
        assert_eq!(all[0].outcome, Some(Outcome::NeedsYou));
        assert_eq!(
            all[0].diagnosis.as_deref(),
            Some("nas is unreachable; nothing to look at until it answers")
        );
        assert_ne!(all[0].diagnosis.as_deref(), Some(NO_CONCLUSION));
        assert_eq!(model.calls(), 0);
        task.abort();
    }

    /// An outpost whose restarts succeed or fail as told, and whose units are in
    /// `state`; it notes each request and when it came.
    struct FixCaller {
        restart_ok: bool,
        state: &'static str,
        /// A unit that stays failed, whatever is restarted.
        broken: Option<&'static str>,
        seen: Mutex<Vec<(&'static str, Instant)>>,
    }

    impl FixCaller {
        fn new(restart_ok: bool, state: &'static str) -> Arc<FixCaller> {
            Arc::new(FixCaller {
                restart_ok,
                state,
                broken: None,
                seen: Mutex::new(Vec::new()),
            })
        }
        /// Restarts work and units are active, except `unit`, which stays failed.
        fn broken(unit: &'static str) -> Arc<FixCaller> {
            Arc::new(FixCaller {
                restart_ok: true,
                state: "active",
                broken: Some(unit),
                seen: Mutex::new(Vec::new()),
            })
        }
        fn seen(&self) -> Vec<&'static str> {
            self.seen.lock().unwrap().iter().map(|(n, _)| *n).collect()
        }
        fn at(&self, name: &str) -> Instant {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap()
                .1
        }
    }

    impl OutpostCaller for FixCaller {
        fn call<'a>(
            &'a self,
            _host: &'a Host,
            _cfg: &'a Config,
            req: &'a Request,
        ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
            self.seen.lock().unwrap().push((req.name(), Instant::now()));
            let resp = match req {
                Request::RestartUnit { unit } if self.restart_ok => {
                    Response::data(json!({"restarted": unit}))
                }
                Request::RestartUnit { .. } => Response::error("systemctl failed (exit 1)"),
                Request::UnitStatus { unit } if Some(unit.as_str()) == self.broken => {
                    Response::data(json!({"Id": unit, "ActiveState": "failed"}))
                }
                Request::UnitStatus { unit } => {
                    Response::data(json!({"Id": unit, "ActiveState": self.state}))
                }
                _ => Response::data(json!({"lines": []})),
            };
            Box::pin(async move { Ok(resp) })
        }
    }

    fn fixes_config() -> Config {
        let mut cfg = config("http://127.0.0.1:9");
        cfg.caretaker.fixes = true;
        cfg
    }

    fn restart() -> Turn {
        call(
            "c1",
            "restart_unit",
            json!({"host": "nas", "unit": "nginx"}),
        )
    }

    fn conclude_fixed() -> Turn {
        call(
            "c2",
            "conclude",
            json!({"outcome": "fixed", "diagnosis": "nginx had stopped; restarted it"}),
        )
    }

    /// Starts the runner, lets it settle and raises a warning on nas; returns when the
    /// investigation has had its turns (about 65 s later).
    async fn incident_with(
        hub: &Arc<Hub>,
        turns: Vec<Turn>,
        caller: Arc<FixCaller>,
    ) -> tokio::task::JoinHandle<()> {
        let task = tokio::spawn(runner_with(hub, FakeModel::scripted(turns), caller).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(hub);
        sleep(Duration::from_secs(65)).await;
        task
    }

    fn tools_of(hub: &Hub, id: i64) -> Vec<(String, bool)> {
        hub.store()
            .actions_for(id)
            .unwrap()
            .into_iter()
            .map(|a| {
                assert_eq!(a.mode, ActionMode::Auto);
                (a.tool, a.ok)
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn fixed_without_a_successful_fix_is_needs_you() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::new(false, "active");
        let task = incident_with(&hub, vec![restart(), conclude_fixed()], caller.clone()).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed, "no wait without a fix");
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
        assert_eq!(inc.diagnosis.as_deref(), Some(verify::NO_FIX));
        assert_eq!(tools_of(&hub, inc.id), vec![("restart_unit".into(), false)]);
        sleep(Duration::from_secs(120)).await;
        assert_eq!(caller.seen(), vec!["restart_unit"], "nothing checked");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn restart_that_does_not_hold_is_needs_you() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::new(true, "failed");
        let task = incident_with(&hub, vec![restart(), conclude_fixed()], caller.clone()).await;
        // the model is done; Garrix waits, and the wall says so
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Running);
        let s = hub.snapshot().caretaker;
        assert_eq!(s.investigating.as_deref(), Some("nas"));
        assert!(s.checking);
        assert_eq!(caller.seen(), vec!["restart_unit"]);
        sleep(Duration::from_secs(verify::VERIFY_SECS)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
        assert_eq!(
            inc.diagnosis.as_deref(),
            Some(
                "the fix did not hold: restart of nginx.service on nas did not hold: ActiveState is failed"
            )
        );
        assert_eq!(
            tools_of(&hub, inc.id),
            vec![("restart_unit".into(), true), ("unit_status".into(), true)]
        );
        assert_eq!(caller.seen(), vec!["restart_unit", "unit_status"]);
        assert!(
            caller.at("unit_status") - caller.at("restart_unit")
                >= Duration::from_secs(verify::VERIFY_SECS)
        );
        let recap = inc.recap.as_deref().unwrap();
        assert!(recap.contains("Checked: unit_status on nas\n"), "{recap}");
        assert!(
            recap.contains("Changed: restart_unit nginx.service on nas (ok)"),
            "{recap}"
        );
        let s = hub.snapshot().caretaker;
        assert_eq!(s.investigating, None);
        assert!(!s.checking);
        // no second fix
        sleep(Duration::from_secs(300)).await;
        assert_eq!(caller.seen(), vec!["restart_unit", "unit_status"]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn held_fix_closes_fixed() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::new(true, "active");
        let task = incident_with(&hub, vec![restart(), conclude_fixed()], caller.clone()).await;
        assert_eq!(incidents(&hub)[0].state, IncidentState::Running);
        // fixes turned off during the wait: the check is a read, so it still runs
        let mut cfg = (*hub.config()).clone();
        cfg.caretaker.fixes = false;
        hub.set_config(cfg);
        sleep(Duration::from_secs(verify::VERIFY_SECS)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::Fixed), "{inc:?}");
        assert_eq!(
            inc.diagnosis.as_deref(),
            Some("nginx had stopped; restarted it")
        );
        assert_eq!(
            tools_of(&hub, inc.id),
            vec![("restart_unit".into(), true), ("unit_status".into(), true)]
        );
        let recap = inc.recap.as_deref().unwrap();
        assert!(recap.starts_with("nas: fixed — "), "{recap}");
        assert!(recap.contains("Checked: unit_status on nas\n"), "{recap}");
        assert!(
            recap.contains("Changed: restart_unit nginx.service on nas (ok)"),
            "{recap}"
        );
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_fix_concluded_no_action_closes_fixed() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::new(true, "active");
        let none = call(
            "c2",
            "conclude",
            json!({"outcome": "no_action", "diagnosis": "nginx had stopped; restarted it"}),
        );
        let task = incident_with(&hub, vec![restart(), none], caller.clone()).await;
        sleep(Duration::from_secs(verify::VERIFY_SECS)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::Fixed), "{inc:?}");
        assert_eq!(caller.seen(), vec!["restart_unit", "unit_status"]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn restarting_another_unit_while_the_trigger_stays_failed_is_needs_you() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::broken("php-fpm.service");
        let model = FakeModel::scripted(vec![restart(), conclude_fixed()]);
        let task = tokio::spawn(runner_with(&hub, model, caller.clone()).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        hub.record_error(&crate::errors::ErrorEvent {
            host: "nas".into(),
            source: "php-fpm.service".into(),
            level: crate::errors::Level::Error,
            message: "child exited on signal 11 (SIGSEGV)".into(),
            at: now_unix(),
        });
        sleep(Duration::from_secs(65 + verify::VERIFY_SECS)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(
            inc.triggers,
            vec!["error on nas from php-fpm.service: child exited on signal 11 (SIGSEGV)"]
        );
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou), "{inc:?}");
        assert_eq!(
            inc.diagnosis.as_deref(),
            Some(
                "the fix did not hold: php-fpm.service on nas, which triggered the incident, did not hold: ActiveState is failed"
            )
        );
        // the restarted unit was checked first, and held
        assert_eq!(
            caller.seen(),
            vec!["restart_unit", "unit_status", "unit_status"]
        );
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_repeat_guard_closes_needs_you() {
        let hub = Hub::new(fixes_config(), false);
        let now = now_unix();
        for ago in [7200, 3600, 600] {
            hub.store()
                .log_action(&crate::caretaker::records::NewAction {
                    incident: None,
                    at: now - ago,
                    mode: ActionMode::Auto,
                    tool: "restart_unit",
                    host: Some("nas"),
                    args: r#"{"host":"nas","unit":"nginx"}"#,
                    ok: true,
                    result: "{}",
                })
                .unwrap();
        }
        let caller = FixCaller::new(true, "active");
        let task = incident_with(&hub, vec![restart(), conclude_fixed()], caller.clone()).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou), "{inc:?}");
        assert_eq!(
            inc.diagnosis.as_deref(),
            Some(
                "restart_unit nginx.service on nas: already fixed 3 times in 24 h; this needs the owner"
            )
        );
        assert!(caller.seen().is_empty(), "nothing was sent");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn no_fix_no_wait() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::new(true, "active");
        let task = incident_with(
            &hub,
            vec![
                call("c1", "unit_status", json!({"host": "nas", "unit": "nginx"})),
                conclude_recommend(),
            ],
            caller.clone(),
        )
        .await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::Recommend));
        assert!(!hub.snapshot().caretaker.checking);
        assert_eq!(caller.seen(), vec!["unit_status"]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn turning_off_during_the_wait_stops_the_check() {
        let hub = Hub::new(fixes_config(), false);
        let caller = FixCaller::new(true, "active");
        let task = incident_with(&hub, vec![restart(), conclude_fixed()], caller.clone()).await;
        assert!(hub.snapshot().caretaker.checking);
        let mut cfg = (*hub.config()).clone();
        cfg.caretaker.enabled = false;
        hub.set_config(cfg);
        sleep(Duration::from_secs(5)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
        let s = hub.snapshot().caretaker;
        assert_eq!(s.investigating, None);
        assert!(!s.checking);
        sleep(Duration::from_secs(300)).await;
        assert_eq!(caller.seen(), vec!["restart_unit"]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn offline_model_leaves_incidents_queued() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        hub.update(|s| s.caretaker.model_ok = Some(false));
        let model = FakeModel::scripted(vec![conclude_recommend()]);
        let task = tokio::spawn(runner(&hub, model.clone()).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(&hub);
        sleep(Duration::from_secs(300)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Queued, "{inc:?}");
        assert_eq!(inc.outcome, None);
        assert_eq!(model.calls(), 0);
        assert_eq!(hub.snapshot().caretaker.investigating, None);
        // back online: the queued incident is looked into
        hub.update(|s| s.caretaker.model_ok = Some(true));
        sleep(Duration::from_secs(10)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::Recommend), "{inc:?}");
        assert_eq!(model.calls(), 1);
        task.abort();
    }

    /// An outpost whose every call takes two minutes.
    struct HangCaller;

    impl OutpostCaller for HangCaller {
        fn call<'a>(
            &'a self,
            _host: &'a Host,
            _cfg: &'a Config,
            _req: &'a Request,
        ) -> Pin<Box<dyn Future<Output = Result<Response, RunError>> + Send + 'a>> {
            Box::pin(async {
                sleep(Duration::from_secs(120)).await;
                Ok(Response::data(json!({"lines": []})))
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_call_is_in_the_recap() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let model = FakeModel::scripted(vec![call("c1", "logs", json!({"host": "nas"}))]);
        let task = tokio::spawn(runner_with(&hub, model, Arc::new(HangCaller)).run());
        sleep(Duration::from_secs(SETTLE_SECS + 1)).await;
        warn(&hub);
        sleep(Duration::from_secs(65)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Running, "the call hangs");
        let mut off = (*hub.config()).clone();
        off.caretaker.enabled = false;
        hub.set_config(off);
        sleep(Duration::from_secs(5)).await;
        let inc = &incidents(&hub)[0];
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(tools_of(&hub, inc.id), vec![("logs".into(), false)]);
        let recap = inc.recap.as_deref().unwrap();
        assert!(
            recap.contains("Checked: logs on nas (1 refused or failed)"),
            "{recap}"
        );
        let s = hub.snapshot().caretaker;
        assert_eq!(s.investigating, None);
        assert!(!s.checking);
        task.abort();
    }

    #[tokio::test]
    async fn restart_closes_unfinished() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let id = {
            let mut st = hub.store();
            let id = st
                .open_incident("nas", "nas is warn: x", now_unix())
                .unwrap();
            st.start_incident(id, now_unix()).unwrap();
            id
        };
        let task = tokio::spawn(follow_caretaker(hub.clone()));
        let s = wait_for(&hub, "the interrupted incident", |s| {
            !s.caretaker.waiting.is_empty()
        })
        .await;
        assert_eq!(s.caretaker.waiting[0].id, id);
        let inc = hub.store().incident(id).unwrap().unwrap();
        assert_eq!(inc.state, IncidentState::Closed);
        assert_eq!(inc.outcome, Some(Outcome::NeedsYou));
        task.abort();
    }

    #[test]
    fn daily_text_counts_fixed() {
        let counts: BTreeMap<String, u64> = [("fixed", 1), ("needs_you", 1)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let t = daily_text(&counts, 0);
        assert!(t.contains("1 fixed"), "{t}");
        assert!(t.contains("2 looked at"), "{t}");
    }

    #[test]
    fn daily_text_format() {
        let counts: BTreeMap<String, u64> = [("needs_you", 1), ("recommend", 2), ("no_action", 5)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        assert_eq!(
            daily_text(&counts, 1),
            "Last 24 h: 8 looked at: 1 needs you, 2 suggestions, 5 nothing to do. 1 still waiting on you."
        );
        assert_eq!(
            daily_text(&BTreeMap::new(), 0),
            "Last 24 h: nothing came up."
        );
        let one: BTreeMap<String, u64> = [("recommend".to_string(), 1)].into_iter().collect();
        assert_eq!(daily_text(&one, 0), "Last 24 h: 1 looked at: 1 suggestion.");
    }

    #[test]
    fn local_time_is_plausible() {
        let t = local_time(now_unix()).unwrap();
        assert!(t.hour < 24 && t.minute < 60, "{t:?}");
        assert!(t.year >= 2024 && (1..=12).contains(&t.month) && (1..=31).contains(&t.day));
        assert_eq!(t.date().len(), 10);
    }

    #[test]
    fn daily_summary_once_per_date() {
        let at = |hour, minute| LocalTime {
            year: 2026,
            month: 12,
            day: 2,
            hour,
            minute,
        };
        assert_eq!(
            daily_due(at(8, 0), (8, 0), None).as_deref(),
            Some("2026-12-02")
        );
        assert_eq!(
            daily_due(at(8, 0), (8, 0), Some("2026-12-01")).as_deref(),
            Some("2026-12-02")
        );
        assert_eq!(daily_due(at(8, 0), (8, 0), Some("2026-12-02")), None);
        assert_eq!(
            daily_due(at(9, 30), (8, 0), None).as_deref(),
            Some("2026-12-02")
        );
        assert_eq!(daily_due(at(23, 59), (8, 0), Some("2026-12-02")), None);
        assert_eq!(daily_due(at(7, 59), (8, 0), None), None);
    }

    /// A runner whose local time is whatever `minutes` (since midnight) holds.
    fn runner_at(hub: &Arc<Hub>, minutes: Arc<std::sync::atomic::AtomicU32>) -> Runner<FakeModel> {
        runner(hub, FakeModel::scripted(vec![])).local_clock(move |_| {
            let m = minutes.load(std::sync::atomic::Ordering::SeqCst);
            Some(LocalTime {
                year: 2026,
                month: 12,
                day: 2,
                hour: m / 60,
                minute: m % 60,
            })
        })
    }

    #[tokio::test(start_paused = true)]
    async fn daily_summary_after_a_late_start() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let minutes = Arc::new(std::sync::atomic::AtomicU32::new(9 * 60 + 30));
        let task = tokio::spawn(runner_at(&hub, minutes).run());
        let s = wait_for(&hub, "the daily summary", |s| s.caretaker.daily.is_some()).await;
        assert_eq!(
            s.caretaker.daily.as_deref(),
            Some("Last 24 h: nothing came up.")
        );
        assert_eq!(
            hub.store().meta("caretaker_daily_date").unwrap().as_deref(),
            Some("2026-12-02")
        );
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn daily_summary_waits_for_its_time() {
        let hub = Hub::new(config("http://127.0.0.1:9"), false);
        let minutes = Arc::new(std::sync::atomic::AtomicU32::new(7 * 60));
        let task = tokio::spawn(runner_at(&hub, minutes.clone()).run());
        sleep(Duration::from_secs(30)).await;
        assert_eq!(hub.snapshot().caretaker.daily, None);
        assert_eq!(hub.store().meta("caretaker_daily_date").unwrap(), None);
        minutes.store(8 * 60, std::sync::atomic::Ordering::SeqCst);
        wait_for(&hub, "the daily summary", |s| s.caretaker.daily.is_some()).await;
        // once a day: a changed text in meta is not overwritten again today
        hub.store().set_meta("caretaker_daily", "kept").unwrap();
        sleep(Duration::from_secs(30)).await;
        assert_eq!(
            hub.store().meta("caretaker_daily").unwrap().as_deref(),
            Some("kept")
        );
        task.abort();
    }

    #[tokio::test]
    async fn model_health_sets_model_ok() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    c = l.accept() => {
                        let Ok((mut c, _)) = c else { return };
                        let mut buf = [0u8; 1024];
                        let _ = c.read(&mut buf).await;
                        let _ = c
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                            .await;
                    }
                    _ = &mut stopped => return,
                }
            }
        });
        let hub = Hub::new(config(&format!("http://{addr}")), false);
        assert_eq!(hub.snapshot().caretaker.model_ok, None);
        let h = hub.clone();
        let task = tokio::spawn(
            Runner::with(hub.clone(), FakeModel::scripted(vec![]), move || {
                HubToolbox::with_caller(h.clone(), Arc::new(FakeCaller))
            })
            .health_every(Duration::from_millis(50))
            .run(),
        );
        wait_for(&hub, "model ok", |s| s.caretaker.model_ok == Some(true)).await;
        stop.send(()).unwrap();
        wait_for(&hub, "model not ok", |s| {
            s.caretaker.model_ok == Some(false)
        })
        .await;
        task.abort();
    }
}
