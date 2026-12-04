//! 三层生成各阶段累计耗时探针（默认关闭，开启后每个阶段仅两次 `Instant::now()`）。
//!
//! 仅用于基准与诊断：写入使用 `Relaxed` 原子，读取端调用 [`StageTimings::snapshot`]。
//! 关闭状态下热路径只多一次 `AtomicBool::load(Relaxed)`，不改变任何生成语义。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// 单阶段累计计数器（纳秒 + 调用次数）。
#[derive(Debug, Default)]
pub struct StageCounter {
    nanos: AtomicU64,
    calls: AtomicU64,
}

impl StageCounter {
    #[inline]
    pub fn add(&self, nanos: u64) {
        self.nanos.fetch_add(nanos, Ordering::Relaxed);
        self.calls.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn read(&self) -> (u64, u64) {
        (
            self.nanos.load(Ordering::Relaxed),
            self.calls.load(Ordering::Relaxed),
        )
    }
}

/// 三层生成阶段耗时汇总。
///
/// - `base` / `structure` / `decoration`：`ThreeLayerRegionDriver` 的驱动入口（`RegionGenerationCoordinator` 路径）。
/// - `orch_base` / `orch_layer2` / `orch_layer3` / `orch_assemble`：`ThreeLayerLocalOrchestrator` 内部阶段（拉取式路径）。
#[derive(Debug, Default)]
pub struct StageTimings {
    enabled: AtomicBool,
    pub base: StageCounter,
    pub structure: StageCounter,
    pub decoration: StageCounter,
    pub orch_base: StageCounter,
    pub orch_layer2: StageCounter,
    pub orch_layer3: StageCounter,
    pub orch_assemble: StageCounter,
}

/// 阶段耗时快照（毫秒/调用）。
#[derive(Clone, Copy, Debug, Default)]
pub struct StageTimingSnapshot {
    pub base_ms: f64,
    pub base_calls: u64,
    pub structure_ms: f64,
    pub structure_calls: u64,
    pub decoration_ms: f64,
    pub decoration_calls: u64,
    pub orch_base_ms: f64,
    pub orch_base_calls: u64,
    pub orch_layer2_ms: f64,
    pub orch_layer2_calls: u64,
    pub orch_layer3_ms: f64,
    pub orch_layer3_calls: u64,
    pub orch_assemble_ms: f64,
    pub orch_assemble_calls: u64,
}

impl StageTimingSnapshot {
    /// 按调用次数折算的每区块毫秒数（`calls == 0` 时为 0）。
    pub fn per_call(&self) -> Vec<(&'static str, f64, u64)> {
        let f = |name: &'static str, ms: f64, calls: u64| {
            (name, if calls == 0 { 0.0 } else { ms / calls as f64 }, calls)
        };
        vec![
            f("driver.base", self.base_ms, self.base_calls),
            f("driver.structure", self.structure_ms, self.structure_calls),
            f("driver.decoration", self.decoration_ms, self.decoration_calls),
            f("orch.base", self.orch_base_ms, self.orch_base_calls),
            f("orch.layer2", self.orch_layer2_ms, self.orch_layer2_calls),
            f("orch.layer3", self.orch_layer3_ms, self.orch_layer3_calls),
            f("orch.assemble", self.orch_assemble_ms, self.orch_assemble_calls),
        ]
    }
}

impl StageTimings {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 开启阶段计时（幂等）。生产默认关闭。
    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Relaxed);
    }

    /// 清零全部计数器（保留开关状态）。
    pub fn reset(&self) {
        for c in [
            &self.base,
            &self.structure,
            &self.decoration,
            &self.orch_base,
            &self.orch_layer2,
            &self.orch_layer3,
            &self.orch_assemble,
        ] {
            c.nanos.store(0, Ordering::Relaxed);
            c.calls.store(0, Ordering::Relaxed);
        }
    }

    pub fn snapshot(&self) -> StageTimingSnapshot {
        let ms = |c: &StageCounter| {
            let (n, calls) = c.read();
            (n as f64 / 1_000_000.0, calls)
        };
        let (base_ms, base_calls) = ms(&self.base);
        let (structure_ms, structure_calls) = ms(&self.structure);
        let (decoration_ms, decoration_calls) = ms(&self.decoration);
        let (orch_base_ms, orch_base_calls) = ms(&self.orch_base);
        let (orch_layer2_ms, orch_layer2_calls) = ms(&self.orch_layer2);
        let (orch_layer3_ms, orch_layer3_calls) = ms(&self.orch_layer3);
        let (orch_assemble_ms, orch_assemble_calls) = ms(&self.orch_assemble);
        StageTimingSnapshot {
            base_ms,
            base_calls,
            structure_ms,
            structure_calls,
            decoration_ms,
            decoration_calls,
            orch_base_ms,
            orch_base_calls,
            orch_layer2_ms,
            orch_layer2_calls,
            orch_layer3_ms,
            orch_layer3_calls,
            orch_assemble_ms,
            orch_assemble_calls,
        }
    }
}

/// 计时区间守卫：构造时记录起点，`Drop` 时把纳秒累加到目标计数器。
///
/// 关闭状态下不调用 `Instant::now()`，因此热路径开销是一次原子读。
pub struct StageScope<'a> {
    counter: Option<&'a StageCounter>,
    start: Option<std::time::Instant>,
}

impl<'a> StageScope<'a> {
    #[inline]
    pub fn new(timings: &'a StageTimings, counter: fn(&'a StageTimings) -> &'a StageCounter) -> Self {
        if timings.is_enabled() {
            Self {
                counter: Some(counter(timings)),
                start: Some(std::time::Instant::now()),
            }
        } else {
            Self {
                counter: None,
                start: None,
            }
        }
    }
}

impl Drop for StageScope<'_> {
    #[inline]
    fn drop(&mut self) {
        if let (Some(c), Some(s)) = (self.counter, self.start) {
            c.add(s.elapsed().as_nanos() as u64);
        }
    }
}
