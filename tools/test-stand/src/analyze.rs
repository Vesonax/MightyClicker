//! Turns the stand's event log, the engine's traces and the process samples into the
//! test report (markdown + json). Every number in the report is computed from recorded
//! timestamps; nothing is assumed.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::util::{ev, tag, Ev, MS};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TraceEntry {
    pub t: u64,
    pub kind: u8,
    pub a: u32,
    pub b: u32,
}

/// Engine trace kinds (must match `mightyclicker::engine::tk`).
#[allow(dead_code)] // the full trace vocabulary is documented here; the analyzer uses a subset
pub mod tk {
    pub const PDOWN: u8 = 1;
    pub const PUP: u8 = 2;
    pub const CLICK: u8 = 3;
    pub const SACK: u8 = 4;
    pub const KEY: u8 = 5;
    pub const STATE: u8 = 7;
    pub const FG: u8 = 8;
    pub const TOGGLE: u8 = 9;
}

pub fn parse_trace(text: &str) -> Vec<TraceEntry> {
    let mut v = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 || line.trim().is_empty() {
            continue;
        }
        let mut it = line.split(',');
        let (Some(t), Some(kind), Some(a), Some(b)) = (it.next(), it.next(), it.next(), it.next())
        else {
            continue;
        };
        if let (Ok(t), Ok(kind), Ok(a), Ok(b)) = (t.parse(), kind.parse(), a.parse(), b.parse()) {
            v.push(TraceEntry { t, kind, a, b });
        }
    }
    v.sort_by_key(|e| e.t);
    v
}

#[derive(Clone, Debug)]
pub struct ScenarioInfo {
    pub idx: u32,
    pub group: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct ScenarioRun {
    pub info: ScenarioInfo,
    pub t0: u64,
    pub t1: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ProcSample {
    pub t: u64,
    pub cpu_ns: u64,
    pub mem_bytes: u64,
}

pub struct Block {
    pub title: String,
    pub rows: Vec<(String, String)>,
    pub checks: Vec<(String, bool, String)>,
    pub metrics: Value,
}

impl Block {
    fn new(title: &str) -> Self {
        Self {
            title: title.to_string(),
            rows: Vec::new(),
            checks: Vec::new(),
            metrics: json!({}),
        }
    }
    fn row(&mut self, k: &str, v: impl Into<String>) {
        self.rows.push((k.to_string(), v.into()));
    }
    fn check(&mut self, name: &str, ok: bool, detail: impl Into<String>) {
        self.checks.push((name.to_string(), ok, detail.into()));
    }
    pub fn result(&self) -> Option<bool> {
        if self.checks.is_empty() {
            None
        } else {
            Some(self.checks.iter().all(|c| c.1))
        }
    }
}

pub struct Report {
    pub environment: Vec<(String, String)>,
    pub blocks: Vec<Block>,
    pub global_checks: Vec<(String, bool, String)>,
}

// ------------------------------------------------------------------ helpers

pub struct Log<'a> {
    pub ev: &'a [Ev],
    pub trace: &'a [TraceEntry],
}

fn slice<T>(v: &[T], t0: u64, t1: u64, key: impl Fn(&T) -> u64) -> &[T] {
    let lo = v.partition_point(|e| key(e) < t0);
    let hi = v.partition_point(|e| key(e) <= t1);
    &v[lo..hi]
}

fn times(log: &Log, kind: u8, t0: u64, t1: u64, pred: impl Fn(&Ev) -> bool) -> Vec<u64> {
    slice(log.ev, t0, t1, |e| e.t)
        .iter()
        .filter(|e| e.kind == kind && pred(e))
        .map(|e| e.t)
        .collect()
}

fn count(log: &Log, kind: u8, t0: u64, t1: u64, pred: impl Fn(&Ev) -> bool) -> usize {
    times(log, kind, t0, t1, pred).len()
}

fn trace_times(
    log: &Log,
    kind: u8,
    t0: u64,
    t1: u64,
    pred: impl Fn(&TraceEntry) -> bool,
) -> Vec<u64> {
    slice(log.trace, t0, t1, |e| e.t)
        .iter()
        .filter(|e| e.kind == kind && pred(e))
        .map(|e| e.t)
        .collect()
}

fn trace_count(log: &Log, kind: u8, t0: u64, t1: u64, pred: impl Fn(&TraceEntry) -> bool) -> usize {
    trace_times(log, kind, t0, t1, pred).len()
}

#[derive(Default, Clone, Debug)]
struct Stats {
    n: usize,
    mean: f64,
    p50: f64,
    p95: f64,
    max: f64,
}

fn stats(values: &[u64]) -> Stats {
    if values.is_empty() {
        return Stats::default();
    }
    let mut s: Vec<u64> = values.to_vec();
    s.sort_unstable();
    let n = s.len();
    let at = |q: f64| -> f64 {
        let pos = q * (n - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        s[lo] as f64 + (s[hi] as f64 - s[lo] as f64) * (pos - lo as f64)
    };
    Stats {
        n,
        mean: s.iter().map(|&v| v as f64).sum::<f64>() / n as f64,
        p50: at(0.5),
        p95: at(0.95),
        max: s[n - 1] as f64,
    }
}

fn diffs(t: &[u64]) -> Vec<u64> {
    t.windows(2).map(|w| w[1].saturating_sub(w[0])).collect()
}

fn us(v: f64) -> String {
    if v < 1000.0 {
        format!("{v:.0} µs")
    } else if v < 100_000.0 {
        format!("{:.2} ms", v / 1000.0)
    } else {
        format!("{:.1} ms", v / 1000.0)
    }
}

fn ms(v: f64) -> f64 {
    v / 1_000_000.0
}

fn fmt_stats(s: &Stats, unit_ns: bool) -> String {
    if s.n == 0 {
        return "—".into();
    }
    if unit_ns {
        format!(
            "p50 {} · p95 {} · max {} (n={})",
            us(s.p50),
            us(s.p95),
            us(s.max),
            s.n
        )
    } else {
        format!(
            "mean {:.2} · p50 {:.2} · p95 {:.2} · max {:.2} (n={})",
            s.mean, s.p50, s.p95, s.max, s.n
        )
    }
}

fn stats_json(s: &Stats) -> Value {
    json!({ "n": s.n, "mean": s.mean, "p50": s.p50, "p95": s.p95, "max": s.max })
}

struct Tap {
    t_down: u64,
    t_up: u64,
}

/// Finds driver taps (MARK_TAP_START .. MARK_TAP_END) in a window.
fn taps(log: &Log, t0: u64, t1: u64, scenario: u32) -> Vec<Tap> {
    let mut out: Vec<Tap> = Vec::new();
    for e in slice(log.ev, t0, t1, |e| e.t) {
        if e.kind == ev::MARK && e.a == ev::MARK_TAP_START && e.b == scenario {
            out.push(Tap { t_down: 0, t_up: 0 });
        } else if let Some(tap) = out.last_mut() {
            match e.kind {
                ev::DRV_MDOWN if tap.t_down == 0 => tap.t_down = e.t,
                ev::DRV_MUP if tap.t_down != 0 && tap.t_up == 0 => tap.t_up = e.t,
                _ => {}
            }
        }
    }
    out.into_iter()
        .filter(|t| t.t_down != 0 && t.t_up != 0)
        .collect()
}

fn hold_window(log: &Log, t0: u64, t1: u64, scenario: u32) -> Option<(u64, u64, u64, u64)> {
    let w = slice(log.ev, t0, t1, |e| e.t);
    let starts: Vec<u64> = w
        .iter()
        .filter(|e| e.kind == ev::MARK && e.a == ev::MARK_HOLD_START && e.b == scenario)
        .map(|e| e.t)
        .collect();
    let ends: Vec<u64> = w
        .iter()
        .filter(|e| e.kind == ev::MARK && e.a == ev::MARK_HOLD_END && e.b == scenario)
        .map(|e| e.t)
        .collect();
    let (hs, he) = (*starts.first()?, *ends.first()?);
    let t_down = times(log, ev::DRV_MDOWN, hs, he, |_| true)
        .first()
        .copied()?;
    let t_up = times(log, ev::DRV_MUP, t_down, he, |_| true)
        .first()
        .copied()?;
    Some((hs, he, t_down, t_up))
}

const ENGINE_MOUSE: fn(&Ev) -> bool = |e| e.b == tag::ENGINE;
const ANY: fn(&Ev) -> bool = |_| true;

// ------------------------------------------------------------------ blocks

pub fn analyze_scenario(sc: &ScenarioRun, log: &Log) -> Block {
    let (t0, t1) = (sc.t0, sc.t1 + 200 * MS);
    let mut parts = sc.info.name.splitn(2, '/');
    let cat = parts.next().unwrap_or("");
    let detail = parts.next().unwrap_or("");
    let mut b = match cat {
        "setup" => setup_block(sc, log, t0, t1),
        "taps" => taps_block(sc, log, t0, t1, detail),
        "hold" => hold_block(sc, log, t0, t1, detail),
        "release" => release_block(sc, log, t0, t1),
        "toggle" => toggle_block(sc, log, t0, t1, detail),
        "remap" => remap_block(sc, log, t0, t1, detail),
        "focus" => focus_block(sc, log, t0, t1, detail),
        _ => generic_block(sc, log, t0, t1),
    };
    b.title = format!(
        "[{}] {} — {}",
        sc.info.group,
        sc.info.name,
        verdict(b.result())
    );
    b.metrics["scenario"] = json!(sc.info.name);
    b.metrics["group"] = json!(sc.info.group);
    b.metrics["t0"] = json!(sc.t0);
    b.metrics["t1"] = json!(sc.t1);
    b
}

fn verdict(r: Option<bool>) -> &'static str {
    match r {
        Some(true) => "PASS",
        Some(false) => "FAIL",
        None => "INFO",
    }
}

fn generic_block(_sc: &ScenarioRun, log: &Log, t0: u64, t1: u64) -> Block {
    let mut b = Block::new("");
    let w = slice(log.ev, t0, t1, |e| e.t);
    let mut kinds: HashMap<u8, usize> = HashMap::new();
    for e in w {
        *kinds.entry(e.kind).or_default() += 1;
    }
    let mut list: Vec<String> = kinds
        .iter()
        .map(|(k, n)| format!("kind {k}: {n}"))
        .collect();
    list.sort();
    b.row("events", list.join(", "));
    b
}

fn setup_block(_sc: &ScenarioRun, log: &Log, t0: u64, t1: u64) -> Block {
    let mut b = Block::new("setup");
    let f2 = times(log, ev::DRV_KDOWN, t0, t1, |e| e.a == 0x71);
    let toggles = trace_times(log, tk::TOGGLE, t0, t1, |e| e.a == 1);
    let active = trace_times(log, tk::STATE, t0, t1, |e| e.a == 1);
    let f2_hook = times(log, ev::OBS_KDOWN, t0, t1, |e| {
        e.a == 0x71 && e.b == tag::DRIVER
    });
    let mut lat: Vec<u64> = Vec::new();
    if let (Some(&a), Some(&c)) = (f2.first(), toggles.first()) {
        lat.push(c.saturating_sub(a));
    }
    b.row("F2 presses", f2.len().to_string());
    b.row("engine toggle changes", toggles.len().to_string());
    b.row("state → ACTIVE events", active.len().to_string());
    if let (Some(&a), Some(&c)) = (f2.first(), f2_hook.first()) {
        b.row(
            "driver → observer hook (F2 down)",
            us(c.saturating_sub(a) as f64),
        );
    }
    if !lat.is_empty() {
        b.row("F2 send → engine toggled", us(lat[0] as f64));
        b.metrics["toggle_latency_ns"] = json!(lat[0]);
    }
    b.check(
        "engine toggled exactly once",
        toggles.len() == 1,
        format!("{} toggle changes", toggles.len()),
    );
    b.check(
        "state became ACTIVE",
        !active.is_empty(),
        "no ACTIVE transition recorded",
    );
    b
}

fn taps_block(sc: &ScenarioRun, log: &Log, t0: u64, t1: u64, detail: &str) -> Block {
    let mut b = Block::new("taps");
    let taps = taps(log, t0, t1, sc.info.idx);
    let mut first_target: Vec<u64> = Vec::new();
    let mut first_hook: Vec<u64> = Vec::new();
    let mut first_engine: Vec<u64> = Vec::new();
    let mut down_to_hook: Vec<u64> = Vec::new();
    let mut per_tap: Vec<usize> = Vec::new();
    let mut after_per_tap: Vec<usize> = Vec::new();
    let mut after_last_gap: Vec<u64> = Vec::new();
    for tap in &taps {
        let end = tap.t_up + 150 * MS;
        let clicks_t = times(log, ev::RAW_MDOWN, tap.t_down, end, ENGINE_MOUSE);
        let clicks_h = times(log, ev::OBS_MDOWN, tap.t_down, end, ENGINE_MOUSE);
        let clicks_e = trace_times(log, tk::CLICK, tap.t_down, end, |_| true);
        let pdown = trace_times(log, tk::PDOWN, tap.t_down, end, |_| true);
        if let (Some(&c), Some(&p)) = (clicks_t.first(), pdown.first()) {
            first_target.push(c - tap.t_down);
            down_to_hook.push(p - tap.t_down);
        }
        if let Some(&c) = clicks_h.first() {
            first_hook.push(c - tap.t_down);
        }
        if let Some(&c) = clicks_e.first() {
            first_engine.push(c.saturating_sub(tap.t_down));
        }
        let before = clicks_t.iter().filter(|&&t| t <= tap.t_up).count();
        let after = clicks_t.len() - before;
        per_tap.push(before + after);
        after_per_tap.push(after);
        if let Some(&last) = clicks_t.last() {
            if last > tap.t_up {
                after_last_gap.push(last - tap.t_up);
            }
        }
    }
    let with_click = per_tap.iter().filter(|&&n| n >= 1).count();
    let after_total: usize = after_per_tap.iter().sum();
    let taps_with_after = after_per_tap.iter().filter(|&&n| n > 0).count();
    let st_target = stats(&first_target);
    let st_hook = stats(&first_hook);
    let st_engine = stats(&first_engine);
    let st_d2h = stats(&down_to_hook);
    let st_gap = stats(&after_last_gap);
    b.row("taps", taps.len().to_string());
    b.row(
        "taps with ≥ 1 click",
        format!("{with_click} / {}", taps.len()),
    );
    b.row(
        "mean clicks per tap",
        if taps.is_empty() {
            "—".into()
        } else {
            format!(
                "{:.2}",
                per_tap.iter().sum::<usize>() as f64 / taps.len() as f64
            )
        },
    );
    b.row(
        "clicks per tap min / max",
        format!(
            "{} / {}",
            per_tap
                .iter()
                .min()
                .map(|v| v.to_string())
                .unwrap_or_default(),
            per_tap
                .iter()
                .max()
                .map(|v| v.to_string())
                .unwrap_or_default()
        ),
    );
    b.row(
        "physical down → engine hook (delivery)",
        fmt_stats(&st_d2h, true),
    );
    b.row(
        "first click, engine-internal (hook → SendInput)",
        fmt_stats(&st_engine, true),
    );
    b.row(
        "first click at observer hook (synthetic down seen)",
        fmt_stats(&st_hook, true),
    );
    b.row(
        "first click delivered to target window",
        fmt_stats(&st_target, true),
    );
    b.row(
        "clicks after release (total, all taps)",
        format!("{after_total} in {taps_with_after} taps"),
    );
    b.row("last click after release (gap)", fmt_stats(&st_gap, true));
    b.metrics = json!({
        "taps": taps.len(),
        "taps_with_click": with_click,
        "after_release_total": after_total,
        "first_click_target_ns": stats_json(&st_target),
        "first_click_engine_ns": stats_json(&st_engine),
        "first_click_hook_ns": stats_json(&st_hook),
        "down_to_hook_ns": stats_json(&st_d2h),
        "after_release_gap_ns": stats_json(&st_gap),
    });
    b.check(
        "every tap produced at least one click",
        with_click == taps.len() && !taps.is_empty(),
        format!("{with_click}/{}", taps.len()),
    );
    let limit = if detail.starts_with("short") {
        0
    } else {
        taps.len() / 10
    };
    b.check(
        "clicks after release within tolerance",
        after_total <= limit,
        format!("{after_total} > {limit}"),
    );
    b
}

fn hold_block(sc: &ScenarioRun, log: &Log, t0: u64, t1: u64, detail: &str) -> Block {
    let mut b = Block::new("hold");
    let Some((_, _, t_down, t_up)) = hold_window(log, t0, t1, sc.info.idx) else {
        b.row("hold", "not found");
        b.check("hold recorded", false, "no hold markers");
        return b;
    };
    let steady = (t_down + 150 * MS, t_up.saturating_sub(150 * MS));
    let dur_s = (steady.1 - steady.0) as f64 / 1e9;
    let clicks_t = times(log, ev::RAW_MDOWN, steady.0, steady.1, ENGINE_MOUSE);
    let clicks_h = times(log, ev::OBS_MDOWN, steady.0, steady.1, ENGINE_MOUSE);
    let cps_t = clicks_t.len() as f64 / dur_s;
    let cps_h = clicks_h.len() as f64 / dur_s;
    let iv_t = stats(&diffs(&clicks_t));
    let iv_h = stats(&diffs(&clicks_h));
    let phys = count(log, ev::RAW_MDOWN, t_down, t_up, |e| e.b == tag::DRIVER);
    let any_phys = count(log, ev::RAW_MDOWN, t_down, t_up, |e| e.b != tag::ENGINE);
    let obs_down = count(log, ev::OBS_MDOWN, t_down, t_up + 100 * MS, ENGINE_MOUSE);
    let obs_up = count(log, ev::OBS_MUP, t_down, t_up + 100 * MS, ENGINE_MOUSE);
    let tgt_down = count(log, ev::RAW_MDOWN, t_down, t_up + 100 * MS, ENGINE_MOUSE);
    let tgt_up = count(log, ev::RAW_MUP, t_down, t_up + 100 * MS, ENGINE_MOUSE);
    let eng_hook = trace_count(log, tk::CLICK, t_down, t_up + 100 * MS, |e| e.b == 0);
    let eng_clicker = trace_count(log, tk::CLICK, t_down, t_up + 100 * MS, |e| e.b == 1);
    let configured: Option<u32> = detail.strip_prefix("cps_").and_then(|s| s.parse().ok());
    b.row(
        "hold duration",
        format!("{:.2} s", (t_up - t_down) as f64 / 1e9),
    );
    b.row("CPS delivered to target (steady)", format!("{:.1}", cps_t));
    b.row("CPS at observer hook (steady)", format!("{:.1}", cps_h));
    if let Some(c) = configured {
        b.row("configured CPS", c.to_string());
        b.row(
            "deviation from configured",
            format!("{:+.1} %", (cps_t - c as f64) / c as f64 * 100.0),
        );
    }
    b.row(
        "click intervals at target (ms)",
        fmt_stats(&iv_t, false).replace("(ms)", ""),
    );
    b.row("click intervals at hook (ms)", fmt_stats(&iv_h, false));
    b.row(
        "engine SendInput calls (hook thread / clicker thread)",
        format!("{eng_hook} / {eng_clicker}"),
    );
    b.row(
        "synthetic downs/ups seen by hook",
        format!("{obs_down} / {obs_up}"),
    );
    b.row(
        "synthetic downs/ups delivered to target",
        format!("{tgt_down} / {tgt_up}"),
    );
    b.row(
        "physical LMB downs that leaked to target",
        any_phys.to_string(),
    );
    let (it_mean, it_p95, it_max) = (ms(iv_t.mean), ms(iv_t.p95), ms(iv_t.max));
    let (ih_mean, ih_p95, ih_max) = (ms(iv_h.mean), ms(iv_h.p95), ms(iv_h.max));
    b.metrics = json!({
        "cps_target": cps_t, "cps_hook": cps_h, "configured": configured,
        "intervals_target_ms": { "mean": it_mean, "p95": it_p95, "max": it_max },
        "intervals_hook_ms": { "mean": ih_mean, "p95": ih_p95, "max": ih_max },
        "hook_downs": obs_down, "hook_ups": obs_up, "target_downs": tgt_down, "target_ups": tgt_up,
        "engine_clicks_hook_thread": eng_hook, "engine_clicks_clicker_thread": eng_clicker,
    });
    let _ = phys;
    if let Some(c) = configured {
        let tol = if c >= 900 { 0.10 } else { 0.05 };
        b.check(
            "rate within tolerance",
            (cps_t - c as f64).abs() <= c as f64 * tol,
            format!("{:.1} vs {c} (±{:.0}%)", cps_t, tol * 100.0),
        );
    } else {
        b.check(
            "unlimited mode produced clicks",
            cps_t > 0.0,
            format!("{:.0} CPS", cps_t),
        );
    }
    b.check(
        "no physical LMB leaked to target",
        any_phys == 0,
        format!("{any_phys} leaked"),
    );
    b.check(
        "no recursion / no stuck button (hook downs == ups)",
        obs_down == obs_up,
        format!("{obs_down} / {obs_up}"),
    );
    b.check(
        "every synthetic click reached the target",
        tgt_down == tgt_up && tgt_down > 0,
        format!("{tgt_down} / {tgt_up}"),
    );
    b
}

fn release_block(sc: &ScenarioRun, log: &Log, t0: u64, t1: u64) -> Block {
    let mut b = Block::new("release");
    let taps = taps(log, t0, t1, sc.info.idx);
    let mut after_t: Vec<usize> = Vec::new();
    let mut after_h: Vec<usize> = Vec::new();
    let mut gap_t: Vec<u64> = Vec::new();
    let mut stop_lat: Vec<u64> = Vec::new();
    let mut eng_after: Vec<usize> = Vec::new();
    let mut first_lat: Vec<u64> = Vec::new();
    for tap in &taps {
        let end = tap.t_up + 150 * MS;
        let clicks_t = times(log, ev::RAW_MDOWN, tap.t_down, end, ENGINE_MOUSE);
        let clicks_h = times(log, ev::OBS_MDOWN, tap.t_up, end, ENGINE_MOUSE);
        let a_t = clicks_t.iter().filter(|&&t| t > tap.t_up).count();
        after_t.push(a_t);
        after_h.push(clicks_h.len());
        if let Some(&last) = clicks_t.iter().filter(|&&t| t > tap.t_up).last() {
            gap_t.push(last - tap.t_up);
        }
        if let Some(&c) = clicks_t.first() {
            first_lat.push(c - tap.t_down);
        }
        // Engine view: the PUP belonging to this tap and what followed it.
        let pups = trace_times(
            log,
            tk::PUP,
            tap.t_up - 50 * MS,
            tap.t_up + 100 * MS,
            |_| true,
        );
        if let Some(&pup) = pups.first() {
            let next_pd = trace_times(log, tk::PDOWN, pup, pup + 2_000 * MS, |_| true)
                .first()
                .copied()
                .unwrap_or(pup + 100 * MS);
            eng_after.push(trace_count(log, tk::CLICK, pup, next_pd, |_| true));
            if let Some(&sack) = trace_times(log, tk::SACK, pup, next_pd, |_| true).first() {
                stop_lat.push(sack - pup);
            }
        }
    }
    let st_gap = stats(&gap_t);
    let st_stop = stats(&stop_lat);
    let st_first = stats(&first_lat);
    let total_after: usize = after_t.iter().sum();
    let max_after = after_t.iter().copied().max().unwrap_or(0);
    let total_eng_after: usize = eng_after.iter().sum();
    b.row("releases", taps.len().to_string());
    b.row(
        "synthetic clicks after release, seen at target",
        format!(
            "total {total_after}, max per release {max_after}, releases affected {}/{}",
            after_t.iter().filter(|&&n| n > 0).count(),
            taps.len()
        ),
    );
    b.row(
        "synthetic clicks after release, seen at hook",
        format!("total {}", after_h.iter().sum::<usize>()),
    );
    b.row(
        "last click after release (gap at target)",
        fmt_stats(&st_gap, true),
    );
    b.row(
        "engine: SendInput calls after physical-up processed",
        format!(
            "total {total_eng_after}, max per release {}",
            eng_after.iter().copied().max().unwrap_or(0)
        ),
    );
    b.row(
        "engine-internal stop latency (release processed → series confirmed stopped)",
        fmt_stats(&st_stop, true),
    );
    b.row(
        "first click delivered to target",
        fmt_stats(&st_first, true),
    );
    b.metrics = json!({
        "releases": taps.len(), "after_release_target_total": total_after, "after_release_target_max": max_after,
        "after_release_hook_total": after_h.iter().sum::<usize>(), "after_release_gap_ns": stats_json(&st_gap),
        "engine_clicks_after_release_total": total_eng_after, "engine_stop_latency_ns": stats_json(&st_stop),
        "first_click_target_ns": stats_json(&st_first),
    });
    b.check(
        "engine sent nothing after processing the release",
        total_eng_after == 0,
        format!("{total_eng_after} late SendInput calls"),
    );
    let tol = (taps.len() / 5).max(1);
    b.check(
        "late clicks at target within tolerance",
        total_after <= tol,
        format!("{total_after} (tolerance {tol})"),
    );
    b
}

fn toggle_block(sc: &ScenarioRun, log: &Log, t0: u64, t1: u64, detail: &str) -> Block {
    let mut b = Block::new("toggle");
    let f2: Vec<u64> = times(log, ev::DRV_KDOWN, t0, t1, |e| e.a == 0x71);
    let toggles = trace_times(log, tk::TOGGLE, t0, t1, |_| true);
    let clicks_t = |a: u64, z: u64| count(log, ev::RAW_MDOWN, a, z, ENGINE_MOUSE);
    let eng_clicks = |a: u64, z: u64| trace_count(log, tk::CLICK, a, z, |_| true);
    match detail {
        "mid_series" => {
            let mdowns = times(log, ev::DRV_MDOWN, t0, t1, ANY);
            let mups = times(log, ev::DRV_MUP, t0, t1, ANY);
            let (Some(&t_down), Some(&t_f2), Some(&t_up)) =
                (mdowns.first(), f2.first(), mups.first())
            else {
                b.check("events recorded", false, "missing driver events");
                return b;
            };
            let t_toggle = toggles.first().copied();
            let before = clicks_t(t_down, t_f2);
            let after = clicks_t(t_f2 + 5 * MS, t_up + 150 * MS);
            let late_engine = t_toggle
                .map(|tt| eng_clicks(tt, t_up + 150 * MS))
                .unwrap_or(0);
            let t_f2b = f2.get(1).copied();
            let second = mdowns
                .get(1)
                .copied()
                .zip(mups.get(1).copied())
                .map(|(a, z)| clicks_t(a, z + 150 * MS))
                .unwrap_or(0);
            b.row("clicks while holding, before F2", before.to_string());
            b.row("clicks after F2 (off) until release", after.to_string());
            b.row(
                "engine SendInput calls after toggle",
                late_engine.to_string(),
            );
            b.row(
                "F2 send → engine toggled",
                t_toggle
                    .map(|tt| us(tt.saturating_sub(t_f2) as f64))
                    .unwrap_or_else(|| "—".into()),
            );
            b.row(
                "clicks on the next hold after re-enabling",
                second.to_string(),
            );
            b.metrics = json!({ "before": before, "after": after, "late_engine": late_engine, "after_reenable": second, "toggle_latency_ns": t_toggle.map(|tt| tt - t_f2) });
            b.check("clicks before F2", before > 0, before.to_string());
            b.check(
                "no clicks after F2 until release",
                after == 0,
                after.to_string(),
            );
            b.check(
                "engine stopped immediately",
                late_engine == 0,
                late_engine.to_string(),
            );
            b.check(
                "clicks resume after re-enabling",
                second > 0,
                second.to_string(),
            );
            let _ = t_f2b;
        }
        "hold_f2" => {
            let holds = times(log, ev::MARK, t0, t1, |e| {
                e.a == ev::MARK_HOLD_START && e.b == sc.info.idx
            });
            let hold_ends = times(log, ev::MARK, t0, t1, |e| {
                e.a == ev::MARK_HOLD_END && e.b == sc.info.idx
            });
            let h1 = holds
                .first()
                .zip(hold_ends.first())
                .map(|(&a, &z)| clicks_t(a, z + 150 * MS))
                .unwrap_or(usize::MAX);
            let h2 = holds
                .get(1)
                .zip(hold_ends.get(1))
                .map(|(&a, &z)| clicks_t(a, z + 150 * MS))
                .unwrap_or(usize::MAX);
            b.row(
                "F2 down events sent (1 press + 30 auto-repeats)",
                f2.len().to_string(),
            );
            b.row("engine toggle changes", toggles.len().to_string());
            b.row(
                "clicks on hold while held-F2 toggled it off",
                (h1 == usize::MAX)
                    .then_some("—".to_string())
                    .unwrap_or_else(|| h1.to_string()),
            );
            b.row(
                "clicks on hold after a fresh F2 tap",
                (h2 == usize::MAX)
                    .then_some("—".to_string())
                    .unwrap_or_else(|| h2.to_string()),
            );
            b.metrics = json!({ "f2_downs": f2.len(), "toggles": toggles.len(), "hold_while_off": h1, "hold_after_reenable": h2 });
            b.check(
                "holding F2 toggles exactly once",
                toggles.len() == 1,
                format!("{} toggle changes", toggles.len()),
            );
            b.check(
                "autoclicker is off after the toggle",
                h1 == 0,
                h1.to_string(),
            );
            b.check(
                "autoclicker is back on after one more tap",
                h2 > 0,
                h2.to_string(),
            );
        }
        "rapid" => {
            // Each tap = a fresh F2 down after an F2 up.
            let f2_downs = f2.len();
            let mut lat: Vec<u64> = Vec::new();
            let mut ti = 0;
            for &d in &f2 {
                while ti < toggles.len() && toggles[ti] < d {
                    ti += 1;
                }
                if ti < toggles.len() {
                    lat.push(toggles[ti] - d);
                    ti += 1;
                }
            }
            let st = stats(&lat);
            let holds = times(log, ev::MARK, t0, t1, |e| {
                e.a == ev::MARK_HOLD_START && e.b == sc.info.idx
            });
            let hold_ends = times(log, ev::MARK, t0, t1, |e| {
                e.a == ev::MARK_HOLD_END && e.b == sc.info.idx
            });
            let last = holds
                .last()
                .zip(hold_ends.last())
                .map(|(&a, &z)| clicks_t(a, z + 150 * MS))
                .unwrap_or(0);
            b.row("F2 taps", f2_downs.to_string());
            b.row("engine toggle changes", toggles.len().to_string());
            b.row("F2 send → engine toggled", fmt_stats(&st, true));
            b.row(
                "final state: clicks on verification hold (even number of taps)",
                last.to_string(),
            );
            b.metrics = json!({ "taps": f2_downs, "toggles": toggles.len(), "toggle_latency_ns": stats_json(&st), "final_hold_clicks": last });
            b.check(
                "every tap toggled exactly once",
                toggles.len() == f2_downs && f2_downs > 0,
                format!("{}/{}", toggles.len(), f2_downs),
            );
            b.check("final state is ACTIVE", last > 0, last.to_string());
        }
        _ => {}
    }
    b
}

fn remap_block(_sc: &ScenarioRun, log: &Log, t0: u64, t1: u64, detail: &str) -> Block {
    let mut b = Block::new("remap");
    let map = |vk: u32| match vk {
        0x45 => 0x35,
        0x58 => 0x36,
        0x43 => 0x37,
        v => v,
    };
    let expected_make = |vk: u32| match vk {
        0x35 => 0x06,
        0x36 => 0x07,
        0x37 => 0x08,
        _ => 0,
    };
    let downs = |a: u64, z: u64, vk: u32, tg: u32| -> Vec<u64> {
        times(log, ev::RAW_KDOWN, a, z, |e| {
            e.a == vk && (tg == u32::MAX || (e.b & 0xFF) == tg)
        })
    };
    let ups = |a: u64, z: u64, vk: u32, tg: u32| -> Vec<u64> {
        times(log, ev::RAW_KUP, a, z, |e| {
            e.a == vk && (tg == u32::MAX || (e.b & 0xFF) == tg)
        })
    };
    match detail {
        "basic" => {
            let mut all_ok = true;
            for src in [0x45u32, 0x58, 0x43] {
                let d = times(log, ev::DRV_KDOWN, t0, t1, |e| e.a == src);
                let u = times(log, ev::DRV_KUP, t0, t1, |e| e.a == src);
                let (Some(&td), Some(&tu)) = (d.first(), u.first()) else {
                    all_ok = false;
                    continue;
                };
                let tgt = map(src);
                let got_d = downs(td, td + 50 * MS, tgt, tag::ENGINE);
                let got_u = ups(tu, tu + 50 * MS, tgt, tag::ENGINE);
                let leak_d = downs(td, tu + 50 * MS, src, u32::MAX);
                let leak_u = ups(td, tu + 50 * MS, src, u32::MAX);
                let make = got_d.first().and_then(|_| {
                    slice(log.ev, td, td + 50 * MS, |e| e.t)
                        .iter()
                        .find(|e| e.kind == ev::RAW_KDOWN && e.a == tgt)
                        .map(|e| (e.b >> 8) & 0xFF)
                });
                let name = |vk: u32| {
                    char::from_u32(vk)
                        .map(|c| c.to_string())
                        .unwrap_or_default()
                };
                let ok = !got_d.is_empty()
                    && !got_u.is_empty()
                    && leak_d.is_empty()
                    && leak_u.is_empty()
                    && make == Some(expected_make(tgt));
                all_ok &= ok;
                b.row(
                    &format!("{} → {}", name(src), name(tgt)),
                    format!(
                        "down {} · up {} · source leaked {} · make code {:#04X} (expected {:#04X}) · down latency {} · up latency {}",
                        got_d.len(),
                        got_u.len(),
                        leak_d.len() + leak_u.len(),
                        make.unwrap_or(0),
                        expected_make(tgt),
                        got_d.first().map(|t| us((*t - td) as f64)).unwrap_or_else(|| "—".into()),
                        got_u.first().map(|t| us((*t - tu) as f64)).unwrap_or_else(|| "—".into()),
                    ),
                );
            }
            b.check(
                "E/X/C are remapped to 5/6/7, source suppressed, scan codes correct",
                all_ok,
                "see rows",
            );
        }
        "hold" => {
            let d = times(log, ev::DRV_KDOWN, t0, t1, |e| e.a == 0x45);
            let u = times(log, ev::DRV_KUP, t0, t1, |e| e.a == 0x45);
            let (Some(&td), Some(&tu)) = (d.first(), u.last()) else {
                b.check("events recorded", false, "no E press");
                return b;
            };
            let downs5 = downs(td, tu, 0x35, tag::ENGINE);
            let ups5 = ups(tu, tu + 100 * MS, 0x35, tag::ENGINE);
            let leak_e = downs(td, tu + 100 * MS, 0x45, u32::MAX);
            b.row(
                "E down events sent (1 press + auto-repeats)",
                d.len().to_string(),
            );
            b.row(
                "synthetic '5' downs delivered",
                format!(
                    "{} ({} ms after E down)",
                    downs5.len(),
                    downs5.first().map(|t| (t - td) / MS).unwrap_or(0)
                ),
            );
            b.row(
                "synthetic '5' ups delivered",
                format!(
                    "{} ({} ms after E up)",
                    ups5.len(),
                    ups5.first().map(|t| (t - tu) / MS).unwrap_or(0)
                ),
            );
            b.row("physical 'E' leaked to target", leak_e.len().to_string());
            b.metrics = json!({ "e_downs_sent": d.len(), "five_downs": downs5.len(), "five_ups": ups5.len(), "e_leaks": leak_e.len() });
            b.check(
                "press produced a synthetic '5'",
                !downs5.is_empty(),
                downs5.len().to_string(),
            );
            b.check(
                "exactly one '5' release after releasing E",
                ups5.len() == 1,
                ups5.len().to_string(),
            );
            b.check(
                "source key never reached the target",
                leak_e.is_empty(),
                leak_e.len().to_string(),
            );
        }
        "multi" => {
            let seq_d: Vec<u32> = slice(log.ev, t0, t1, |e| e.t)
                .iter()
                .filter(|e| e.kind == ev::RAW_KDOWN && (e.b & 0xFF) == tag::ENGINE)
                .map(|e| e.a)
                .collect();
            let seq_u: Vec<u32> = slice(log.ev, t0, t1, |e| e.t)
                .iter()
                .filter(|e| e.kind == ev::RAW_KUP && (e.b & 0xFF) == tag::ENGINE)
                .map(|e| e.a)
                .collect();
            let leaks = count(log, ev::RAW_KDOWN, t0, t1, |e| {
                matches!(e.a, 0x45 | 0x58 | 0x43)
            });
            let names = |v: &[u32]| {
                v.iter()
                    .map(|&k| char::from_u32(k).unwrap_or('?'))
                    .collect::<String>()
            };
            b.row("driver sequence", "E↓ X↓ C↓ X↑ E↑ C↑".to_string());
            b.row("synthetic downs delivered", names(&seq_d));
            b.row("synthetic ups delivered", names(&seq_u));
            b.row("physical E/X/C leaked to target", leaks.to_string());
            b.metrics = json!({ "downs": names(&seq_d), "ups": names(&seq_u), "leaks": leaks });
            b.check(
                "downs in press order",
                seq_d == vec![0x35, 0x36, 0x37],
                names(&seq_d),
            );
            b.check(
                "ups in release order",
                seq_u == vec![0x36, 0x35, 0x37],
                names(&seq_u),
            );
            b.check("no source key leaked", leaks == 0, leaks.to_string());
        }
        "disable_mid" => {
            let f2 = times(log, ev::DRV_KDOWN, t0, t1, |e| e.a == 0x71);
            let d = times(log, ev::DRV_KDOWN, t0, t1, |e| e.a == 0x45);
            let u = times(log, ev::DRV_KUP, t0, t1, |e| e.a == 0x45);
            let (Some(&tf), Some(&_td), Some(&tu)) = (f2.first(), d.first(), u.last()) else {
                b.check("events recorded", false, "missing events");
                return b;
            };
            let up5 = ups(tf, tf + 50 * MS, 0x35, tag::ENGINE);
            let downs5_after = downs(tf, tu + 100 * MS, 0x35, tag::ENGINE);
            let e_after = downs(tf, tu, 0x45, tag::DRIVER);
            let e_up = ups(tu - 5 * MS, tu + 50 * MS, 0x45, u32::MAX);
            b.row(
                "F2 pressed while E held → '5' released",
                format!(
                    "{} ({} after F2)",
                    up5.len(),
                    up5.first()
                        .map(|t| us((*t - tf) as f64))
                        .unwrap_or_else(|| "—".into())
                ),
            );
            b.row(
                "synthetic '5' downs after F2",
                downs5_after.len().to_string(),
            );
            b.row(
                "E auto-repeats passed through after F2",
                e_after.len().to_string(),
            );
            b.row("E release passed through", e_up.len().to_string());
            b.metrics = json!({ "five_release_after_toggle": up5.first().map(|t| t - tf), "five_downs_after": downs5_after.len(), "e_pass_through": e_after.len() });
            b.check(
                "synthetic '5' released on disable",
                !up5.is_empty(),
                up5.len().to_string(),
            );
            b.check(
                "no synthetic '5' after disable",
                downs5_after.is_empty(),
                downs5_after.len().to_string(),
            );
            b.check(
                "physical input passes through unchanged after disable",
                !e_after.is_empty() && !e_up.is_empty(),
                format!("{} / {}", e_after.len(), e_up.len()),
            );
        }
        _ => {}
    }
    b
}

fn focus_block(_sc: &ScenarioRun, log: &Log, t0: u64, t1: u64, detail: &str) -> Block {
    let mut b = Block::new("focus");
    let clicks_t = |a: u64, z: u64| count(log, ev::RAW_MDOWN, a, z, ENGINE_MOUSE);
    let f_other = times(log, ev::FOCUS, t0, t1, |e| e.a == 2);
    let f_target = times(log, ev::FOCUS, t0, t1, |e| e.a == 1);
    let mdowns = times(log, ev::DRV_MDOWN, t0, t1, ANY);
    let mups = times(log, ev::DRV_MUP, t0, t1, ANY);
    let states = slice(log.trace, t0, t1, |e| e.t)
        .iter()
        .filter(|e| e.kind == tk::STATE)
        .map(|e| (e.t, e.a))
        .collect::<Vec<_>>();
    match detail {
        "switch" | "switch_no_limit" => {
            let limited = detail == "switch";
            let (Some(&t_o), Some(&t_b), Some(&d0), Some(&_u0), Some(&d1), Some(&u1)) = (
                f_other.first(),
                f_target.first(),
                mdowns.first(),
                mups.first(),
                mdowns.get(1),
                mups.get(1),
            ) else {
                b.check(
                    "events recorded",
                    false,
                    "missing focus/driver events (could not switch foreground?)",
                );
                b.row("focus→other events", f_other.len().to_string());
                b.row("focus→target events", f_target.len().to_string());
                return b;
            };
            let c0 = clicks_t(d0, t_o);
            let c1 = clicks_t(t_o, d1);
            let c2 = clicks_t(d1, u1 + 150 * MS);
            let other_up = count(log, ev::OTH_MUP, t_o, t_b, ANY);
            let other_down = count(log, ev::OTH_MDOWN, t_o, t_b, ANY);
            let s2 = states.iter().find(|s| s.1 == 2).map(|s| s.0);
            let s1 = states.iter().find(|s| s.1 == 1 && s.0 > t_o).map(|s| s.0);
            b.row("clicks before leaving the target", c0.to_string());
            b.row(
                "clicks while the other window was in front (incl. after return, before new press)",
                c1.to_string(),
            );
            b.row("clicks on a new press after returning", c2.to_string());
            b.row(
                "other window received raw LMB down / up",
                format!("{other_down} / {other_up}"),
            );
            b.row(
                "engine: foreground lost → SUSPENDED",
                s2.map(|t| us((t - t_o) as f64))
                    .unwrap_or_else(|| "—".into()),
            );
            b.row(
                "engine: foreground back → ACTIVE",
                s1.map(|t| us((t - t_b) as f64))
                    .unwrap_or_else(|| "—".into()),
            );
            b.metrics = json!({ "before": c0, "while_away": c1, "after_return": c2, "suspended_after_ns": s2.map(|t| t - t_o), "resumed_after_ns": s1.map(|t| t - t_b) });
            b.check("clicks flow while target in front", c0 > 0, c0.to_string());
            if limited {
                b.check(
                    "no synthetic clicks while another window is in front",
                    c1 == 0,
                    c1.to_string(),
                );
                b.check(
                    "state went SUSPENDED then ACTIVE",
                    s2.is_some() && s1.is_some(),
                    format!("{s2:?} / {s1:?}"),
                );
            } else {
                b.check(
                    "active-window restriction off: clicks continue",
                    c1 > 0,
                    c1.to_string(),
                );
            }
            b.check(
                "clicks resume on a fresh press after returning",
                c2 > 0,
                c2.to_string(),
            );
            b.check(
                "physical release passed through to the other window",
                other_up >= 1,
                other_up.to_string(),
            );
        }
        "outside" => {
            let (Some(&t_o), Some(&t_b)) = (f_other.first(), f_target.first()) else {
                b.check("events recorded", false, "could not switch foreground");
                return b;
            };
            let other_down = count(log, ev::OTH_MDOWN, t_o, t_b, ANY);
            let other_e = count(log, ev::OTH_KDOWN, t_o, t_b, |e| e.a == 0x45);
            let other_x = count(log, ev::OTH_KDOWN, t_o, t_b, |e| e.a == 0x58);
            let other_5 = count(log, ev::OTH_KDOWN, t_o, t_b, |e| e.a == 0x35);
            let engine_events = slice(log.ev, t_o, t_b, |e| e.t)
                .iter()
                .filter(|e| {
                    matches!(
                        e.kind,
                        ev::OBS_MDOWN | ev::OBS_MUP | ev::OBS_KDOWN | ev::OBS_KUP
                    ) && e.b == tag::ENGINE
                })
                .count();
            let target_events = slice(log.ev, t_o, t_b, |e| e.t)
                .iter()
                .filter(|e| matches!(e.kind, ev::RAW_MDOWN | ev::RAW_KDOWN))
                .count();
            b.row(
                "other window: LMB downs / E downs / X downs / '5' downs",
                format!("{other_down} / {other_e} / {other_x} / {other_5}"),
            );
            b.row(
                "synthetic (engine) events observed anywhere",
                engine_events.to_string(),
            );
            b.row(
                "events reaching the target while not in front",
                target_events.to_string(),
            );
            b.metrics = json!({ "other_down": other_down, "other_e": other_e, "other_x": other_x, "other_5": other_5, "engine_events": engine_events });
            b.check(
                "input reaches the other window unchanged",
                other_down >= 1 && other_e >= 1 && other_x >= 1 && other_5 == 0,
                format!("{other_down}/{other_e}/{other_x}/{other_5}"),
            );
            b.check(
                "no synthetic events outside the target",
                engine_events == 0,
                engine_events.to_string(),
            );
        }
        _ => {}
    }
    b
}

/// Exit-during-input and idle/resource blocks, built from NOTE markers written by the orchestrator.
pub fn special_blocks(log: &Log, samples: &[ProcSample]) -> Vec<Block> {
    let mut out = Vec::new();
    // exit/during_input: NOTE a=100 (exit requested), NOTE a=101 (process gone)
    let exit_req = times(log, ev::NOTE, 0, u64::MAX, |e| e.a == 100);
    let exit_done = times(log, ev::NOTE, 0, u64::MAX, |e| e.a == 101);
    if let (Some(&tr), Some(&td)) = (exit_req.first(), exit_done.first()) {
        let mut b = Block::new("exit");
        let before = times(log, ev::DRV_MDOWN, tr - 2000 * MS, tr, ANY)
            .first()
            .copied()
            .unwrap_or(tr);
        let clicks_before = count(log, ev::RAW_MDOWN, before, tr, ENGINE_MOUSE);
        let clicks_after = count(
            log,
            ev::RAW_MDOWN,
            td + 50 * MS,
            td + 2000 * MS,
            ENGINE_MOUSE,
        );
        let e_down = times(log, ev::DRV_KDOWN, tr - 2000 * MS, tr, |e| e.a == 0x45)
            .first()
            .copied();
        let up5 = e_down
            .map(|tdn| {
                times(log, ev::RAW_KUP, tdn, td + 100 * MS, |e| {
                    e.a == 0x35 && (e.b & 0xFF) == tag::ENGINE
                })
                .len()
            })
            .unwrap_or(0);
        let late_after_req = count(log, ev::RAW_MDOWN, tr, td, ENGINE_MOUSE);
        b.row(
            "clicks while holding before the exit request",
            clicks_before.to_string(),
        );
        b.row(
            "clicks between exit request and process gone",
            late_after_req.to_string(),
        );
        b.row("clicks after the process exited", clicks_after.to_string());
        b.row(
            "synthetic '5' released on exit (E was held)",
            if e_down.is_some() {
                up5.to_string()
            } else {
                "n/a".into()
            },
        );
        b.row("exit request → process gone", us((td - tr) as f64));
        b.metrics = json!({ "clicks_before": clicks_before, "clicks_during_exit": late_after_req, "clicks_after_exit": clicks_after, "exit_ns": td - tr, "five_released": up5 });
        b.check(
            "no synthetic input after exit",
            clicks_after == 0,
            clicks_after.to_string(),
        );
        if e_down.is_some() {
            b.check("held keys released on exit", up5 >= 1, up5.to_string());
        }
        b.check(
            "exit completed quickly",
            td - tr < 1500 * MS,
            us((td - tr) as f64),
        );
        b.title = format!("[main] exit/during_input — {}", verdict(b.result()));
        out.push(b);
    }
    // idle: NOTE a=300 / 301
    let idle_s = times(log, ev::NOTE, 0, u64::MAX, |e| e.a == 300)
        .first()
        .copied();
    let idle_e = times(log, ev::NOTE, 0, u64::MAX, |e| e.a == 301)
        .first()
        .copied();
    if let (Some(a), Some(z)) = (idle_s, idle_e) {
        let mut b = Block::new("idle");
        if let Some(cpu) = cpu_percent(samples, a, z) {
            b.row("idle duration", format!("{:.1} s", (z - a) as f64 / 1e9));
            b.row("CPU during idle (whole process)", format!("{cpu:.3} %"));
            let mem = samples
                .iter()
                .filter(|s| s.t >= a && s.t <= z)
                .map(|s| s.mem_bytes)
                .max()
                .unwrap_or(0);
            b.row(
                "memory (private) during idle",
                format!("{:.1} MB", mem as f64 / 1048576.0),
            );
            b.metrics = json!({ "idle_cpu_percent": cpu, "idle_mem_bytes": mem, "idle_ns": z - a });
            b.check("idle CPU below 1 %", cpu < 1.0, format!("{cpu:.3} %"));
        }
        b.title = format!("[main] resources/idle — {}", verdict(b.result()));
        out.push(b);
    }
    out
}

pub fn cpu_percent(samples: &[ProcSample], t0: u64, t1: u64) -> Option<f64> {
    let a = samples.iter().filter(|s| s.t <= t0).last()?;
    let b = samples.iter().filter(|s| s.t <= t1).last()?;
    let dt = (b.t - a.t).max(1) as f64;
    Some((b.cpu_ns - a.cpu_ns) as f64 / dt * 100.0)
}

/// Final key-state check from NOTE a=200+vk events (b = 1 if still down).
pub fn stuck_key_check(log: &Log) -> (String, bool) {
    let downs: Vec<String> = slice(log.ev, 0, u64::MAX, |e| e.t)
        .iter()
        .filter(|e| e.kind == ev::NOTE && (200..300).contains(&e.a) && e.b == 1)
        .map(|e| {
            char::from_u32(e.a - 200)
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("{:#x}", e.a - 200))
        })
        .collect();
    let balanced = {
        let d = count(log, ev::OBS_KDOWN, 0, u64::MAX, |e| e.b == tag::ENGINE);
        let u = count(log, ev::OBS_KUP, 0, u64::MAX, |e| e.b == tag::ENGINE);
        d == u
    };
    (
        format!(
            "keys down at end: [{}], synthetic key downs/ups balanced: {}",
            downs.join(", "),
            balanced
        ),
        downs.is_empty() && balanced,
    )
}

pub fn render_markdown(report: &Report) -> String {
    let mut md = String::new();
    md.push_str("# MightyClicker test report\n\n");
    md.push_str("All numbers are measured on the local test stand (`tools/test-stand`): the stand injects tagged input, MightyClicker is started with `--test-input --trace`, and every event is timestamped with QueryPerformanceCounter at three points: when the stand sends it, when it passes the system input hook, and when it is delivered to the target window.\n\n");
    md.push_str("## Environment\n\n");
    for (k, v) in &report.environment {
        md.push_str(&format!("- {k}: {v}\n"));
    }
    md.push_str("\n## Summary\n\n");
    md.push_str("| Scenario | Result | Key metrics |\n|---|---|---|\n");
    for b in &report.blocks {
        let key: Vec<String> = b
            .rows
            .iter()
            .take(3)
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        md.push_str(&format!(
            "| {} | {} | {} |\n",
            b.title.replace("|", "\\|"),
            verdict(b.result()),
            key.join("<br>").replace("|", "\\|")
        ));
    }
    md.push_str("\n## Details\n\n");
    for b in &report.blocks {
        md.push_str(&format!("### {}\n\n", b.title.replace('|', "\\|")));
        if b.rows.is_empty() && b.checks.is_empty() {
            md.push_str("_(no data)_\n\n");
            continue;
        }
        md.push_str("| Metric | Value |\n|---|---|\n");
        for (k, v) in &b.rows {
            md.push_str(&format!(
                "| {} | {} |\n",
                k.replace('|', "\\|"),
                v.replace('|', "\\|")
            ));
        }
        if !b.checks.is_empty() {
            md.push_str("\n| Check | Result | Detail |\n|---|---|---|\n");
            for (name, ok, detail) in &b.checks {
                md.push_str(&format!(
                    "| {} | {} | {} |\n",
                    name.replace('|', "\\|"),
                    if *ok { "PASS" } else { "FAIL" },
                    detail.replace('|', "\\|")
                ));
            }
        }
        md.push('\n');
    }
    if !report.global_checks.is_empty() {
        md.push_str("## Global checks\n\n| Check | Result | Detail |\n|---|---|---|\n");
        for (name, ok, detail) in &report.global_checks {
            md.push_str(&format!(
                "| {} | {} | {} |\n",
                name.replace('|', "\\|"),
                if *ok { "PASS" } else { "FAIL" },
                detail.replace('|', "\\|")
            ));
        }
    }
    md
}

pub fn report_json(report: &Report) -> Value {
    json!({
        "environment": report.environment.iter().map(|(k, v)| json!({"key": k, "value": v})).collect::<Vec<_>>(),
        "scenarios": report.blocks.iter().map(|b| {
            let mut m = b.metrics.clone();
            m["title"] = json!(b.title);
            m["result"] = json!(verdict(b.result()));
            m["rows"] = json!(b.rows.iter().map(|(k, v)| json!({"metric": k, "value": v})).collect::<Vec<_>>());
            m["checks"] = json!(b.checks.iter().map(|(n, ok, d)| json!({"check": n, "ok": ok, "detail": d})).collect::<Vec<_>>());
            m
        }).collect::<Vec<_>>(),
        "global_checks": report.global_checks.iter().map(|(n, ok, d)| json!({"check": n, "ok": ok, "detail": d})).collect::<Vec<_>>(),
    })
}
