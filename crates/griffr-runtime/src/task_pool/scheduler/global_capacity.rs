use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::TryLockError;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::routing::{ResourceRequest, RunClass};
use crate::task_pool::{AdmissionBlockReason, GlobalCapacityMetrics, TaskPoolConfig};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SharedCapacity {
    pub(super) cpu: usize,
    pub(super) blocking: usize,
    pub(super) network: usize,
    pub(super) extract: usize,
    pub(super) reuse_probe: usize,
}

impl SharedCapacity {
    fn from_limits(config: &TaskPoolConfig) -> Self {
        Self {
            cpu: config.cpu_slots,
            blocking: config.blocking_slots,
            network: config.network_slots,
            extract: config.extract_slots,
            reuse_probe: config.reuse_queue_limit.max(1),
        }
    }

    fn from_request(request: &ResourceRequest) -> Self {
        Self {
            cpu: usize::from(request.uses_cpu()),
            blocking: usize::from(request.run == RunClass::Blocking),
            network: usize::from(request.network.is_some()),
            extract: usize::from(request.extract),
            reuse_probe: usize::from(request.reuse_probe),
        }
    }

    fn overlaps(self, other: Self) -> bool {
        (self.cpu > 0 && other.cpu > 0)
            || (self.blocking > 0 && other.blocking > 0)
            || (self.network > 0 && other.network > 0)
            || (self.extract > 0 && other.extract > 0)
            || (self.reuse_probe > 0 && other.reuse_probe > 0)
    }

    fn add(&mut self, demand: Self) {
        self.cpu = self.cpu.saturating_add(demand.cpu);
        self.blocking = self.blocking.saturating_add(demand.blocking);
        self.network = self.network.saturating_add(demand.network);
        self.extract = self.extract.saturating_add(demand.extract);
        self.reuse_probe = self.reuse_probe.saturating_add(demand.reuse_probe);
    }

    fn subtract(&mut self, demand: Self) {
        debug_assert!(self.cpu >= demand.cpu);
        debug_assert!(self.blocking >= demand.blocking);
        debug_assert!(self.network >= demand.network);
        debug_assert!(self.extract >= demand.extract);
        debug_assert!(self.reuse_probe >= demand.reuse_probe);
        self.cpu = self.cpu.saturating_sub(demand.cpu);
        self.blocking = self.blocking.saturating_sub(demand.blocking);
        self.network = self.network.saturating_sub(demand.network);
        self.extract = self.extract.saturating_sub(demand.extract);
        self.reuse_probe = self.reuse_probe.saturating_sub(demand.reuse_probe);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AdmissionDemand {
    execution: SharedCapacity,
    starts_hdiff: bool,
}

impl AdmissionDemand {
    fn from_request(request: &ResourceRequest) -> Self {
        Self {
            execution: SharedCapacity::from_request(request),
            starts_hdiff: request.hdiff_decoder_start,
        }
    }

    fn overlaps(self, other: Self) -> bool {
        (self.starts_hdiff && other.starts_hdiff) || self.execution.overlaps(other.execution)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Waiter {
    runner_id: u64,
    demand: AdmissionDemand,
    seen_probe: u64,
}

#[derive(Debug, Default)]
struct RunnerState {
    usage: SharedCapacity,
    peak: SharedCapacity,
    probe: u64,
    borrow_events: u64,
    admission_denials: u64,
}

#[derive(Debug, Default)]
struct GlobalCapacityState {
    used: SharedCapacity,
    hdiff_decoders: usize,
    peak: SharedCapacity,
    runners: BTreeMap<u64, RunnerState>,
    waiters: VecDeque<Waiter>,
    generation: u64,
    borrow_events: u64,
    admission_denials: u64,
}

#[derive(Debug)]
pub(crate) struct GlobalCapacityAuthority {
    limit: SharedCapacity,
    hdiff_decoder_limit: usize,
    state: Mutex<GlobalCapacityState>,
    next_runner_id: AtomicU64,
    #[cfg(test)]
    contention_events: AtomicU64,
}

impl GlobalCapacityAuthority {
    pub(super) fn new(config: &TaskPoolConfig) -> Arc<Self> {
        Self::with_decoder_limit(config, config.cpu_slots.clamp(1, 2))
    }

    pub(super) fn with_decoder_limit(
        config: &TaskPoolConfig,
        hdiff_decoder_limit: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            limit: SharedCapacity::from_limits(config),
            hdiff_decoder_limit,
            state: Mutex::new(GlobalCapacityState::default()),
            next_runner_id: AtomicU64::new(1),
            #[cfg(test)]
            contention_events: AtomicU64::new(0),
        })
    }

    pub(super) fn register(self: &Arc<Self>) -> GlobalCapacityRunner {
        let runner_id = self.next_runner_id.fetch_add(1, Ordering::Relaxed);
        let mut state = self.lock_state();
        state.runners.entry(runner_id).or_default();
        drop(state);
        GlobalCapacityRunner {
            authority: Arc::clone(self),
            runner_id,
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, GlobalCapacityState> {
        #[cfg(test)]
        match self.state.try_lock() {
            Ok(state) => return state,
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.contention_events.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn release(&self, runner_id: u64, demand: SharedCapacity) {
        let mut state = self.lock_state();
        state.used.subtract(demand);
        if let Some(runner) = state.runners.get_mut(&runner_id) {
            runner.usage.subtract(demand);
        }
        state.generation = state.generation.wrapping_add(1);
        drop(state);
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self) -> (SharedCapacity, SharedCapacity) {
        let state = self.lock_state();
        (state.used, state.peak)
    }

    #[cfg(test)]
    fn contention_count(&self) -> u64 {
        self.contention_events.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub(crate) struct GlobalCapacityRunner {
    authority: Arc<GlobalCapacityAuthority>,
    runner_id: u64,
}

impl GlobalCapacityRunner {
    pub(super) fn with_admission<T>(&self, f: impl FnOnce(&mut GlobalAdmission<'_>) -> T) -> T {
        let mut state = self.authority.lock_state();
        let probe = {
            let runner = state.runners.entry(self.runner_id).or_default();
            runner.probe = runner.probe.wrapping_add(1).max(1);
            runner.probe
        };
        let mut admission = GlobalAdmission {
            authority: Arc::clone(&self.authority),
            runner_id: self.runner_id,
            probe,
            state: &mut state,
        };
        let result = f(&mut admission);
        admission.finish_probe();
        result
    }

    pub(crate) fn id(&self) -> u64 {
        self.runner_id
    }

    pub(super) fn hdiff_decoder_limit(&self) -> usize {
        self.authority.hdiff_decoder_limit
    }

    pub(crate) fn metrics(&self) -> GlobalCapacityMetrics {
        let state = self.authority.lock_state();
        let runner = state.runners.get(&self.runner_id);
        let runner_peak = runner.map_or(SharedCapacity::default(), |runner| runner.peak);
        GlobalCapacityMetrics {
            runner_id: self.runner_id,
            cpu_capacity: self.authority.limit.cpu,
            blocking_capacity: self.authority.limit.blocking,
            network_capacity: self.authority.limit.network,
            extract_capacity: self.authority.limit.extract,
            reuse_probe_capacity: self.authority.limit.reuse_probe,
            global_cpu_peak: state.peak.cpu,
            global_blocking_peak: state.peak.blocking,
            global_network_peak: state.peak.network,
            global_extract_peak: state.peak.extract,
            global_reuse_probe_peak: state.peak.reuse_probe,
            runner_cpu_peak: runner_peak.cpu,
            runner_blocking_peak: runner_peak.blocking,
            runner_network_peak: runner_peak.network,
            runner_extract_peak: runner_peak.extract,
            runner_reuse_probe_peak: runner_peak.reuse_probe,
            global_borrow_events: state.borrow_events,
            global_admission_denials: state.admission_denials,
            borrow_events: runner.map_or(0, |runner| runner.borrow_events),
            admission_denials: runner.map_or(0, |runner| runner.admission_denials),
        }
    }

    pub(super) fn waiting_generation(&self) -> Option<u64> {
        let state = self.authority.lock_state();
        state
            .waiters
            .iter()
            .any(|waiter| waiter.runner_id == self.runner_id)
            .then_some(state.generation)
    }

    pub(super) fn clear_waiters_on_run_exit(&self) -> RunWaiters<'_> {
        RunWaiters(self)
    }

    pub(super) fn wait_for_change(&self, generation: u64, timeout: Duration) {
        let state = self.authority.lock_state();
        if state.generation != generation {
            return;
        }
        drop(state);
        std::thread::sleep(timeout);
    }
}

/// Claims belong to an active scheduling pass. An early graph exit may
/// leave the runner registered for later batches.
pub(super) struct RunWaiters<'a>(&'a GlobalCapacityRunner);

impl Drop for RunWaiters<'_> {
    fn drop(&mut self) {
        let mut state = self.0.authority.lock_state();
        let previous = state.waiters.len();
        state
            .waiters
            .retain(|waiter| waiter.runner_id != self.0.runner_id);
        if state.waiters.len() != previous {
            state.generation = state.generation.wrapping_add(1);
        }
    }
}

impl Drop for GlobalCapacityRunner {
    fn drop(&mut self) {
        let mut state = self.authority.lock_state();
        state
            .waiters
            .retain(|waiter| waiter.runner_id != self.runner_id);
        // A worker may still own execution capacity after a coordinator
        // exits on a dispatch error. Its lease releases global usage on drop.
        state.runners.remove(&self.runner_id);
        state.generation = state.generation.wrapping_add(1);
        drop(state);
    }
}

pub(super) struct GlobalAdmission<'a> {
    authority: Arc<GlobalCapacityAuthority>,
    runner_id: u64,
    probe: u64,
    state: &'a mut GlobalCapacityState,
}

impl GlobalAdmission<'_> {
    pub(super) fn allows(&mut self, request: &ResourceRequest) -> bool {
        self.check(request, |_| {})
    }

    pub(super) fn explain_block(&mut self, request: &ResourceRequest) -> Vec<AdmissionBlockReason> {
        let mut reasons = Vec::new();
        self.check(request, |reason| reasons.push(reason));
        reasons
    }

    fn check(
        &mut self,
        request: &ResourceRequest,
        mut on_block: impl FnMut(AdmissionBlockReason),
    ) -> bool {
        let demand = AdmissionDemand::from_request(request);
        if demand == AdmissionDemand::default() {
            return true;
        }

        let mut blocks = self.capacity_blocks(demand).peekable();
        if blocks.peek().is_some() {
            blocks.for_each(on_block);
        } else if !self.has_fair_turn(demand) {
            on_block(AdmissionBlockReason::GlobalFairness);
        } else {
            return true;
        }
        self.record_waiter(demand);
        false
    }

    fn capacity_blocks(
        &self,
        demand: AdmissionDemand,
    ) -> impl Iterator<Item = AdmissionBlockReason> + use<> {
        use AdmissionBlockReason::*;
        let used = self.state.used;
        let limit = self.authority.limit;
        let execution = demand.execution;
        [
            (
                demand.starts_hdiff
                    && self.state.hdiff_decoders >= self.authority.hdiff_decoder_limit,
                HdiffDecoderMemory,
            ),
            (
                used.cpu.saturating_add(execution.cpu) > limit.cpu,
                GlobalCpu,
            ),
            (
                used.blocking.saturating_add(execution.blocking) > limit.blocking,
                GlobalBlocking,
            ),
            (
                used.network.saturating_add(execution.network) > limit.network,
                GlobalNetwork,
            ),
            (
                used.extract.saturating_add(execution.extract) > limit.extract,
                GlobalExtract,
            ),
            (
                used.reuse_probe.saturating_add(execution.reuse_probe) > limit.reuse_probe,
                GlobalReuseQueue,
            ),
        ]
        .into_iter()
        .filter_map(|(blocked, reason)| blocked.then_some(reason))
    }

    fn record_waiter(&mut self, demand: AdmissionDemand) {
        self.state.admission_denials = self.state.admission_denials.saturating_add(1);
        if let Some(runner) = self.state.runners.get_mut(&self.runner_id) {
            runner.admission_denials = runner.admission_denials.saturating_add(1);
        }
        if let Some(waiter) = self
            .state
            .waiters
            .iter_mut()
            .find(|waiter| waiter.runner_id == self.runner_id && waiter.demand == demand)
        {
            waiter.seen_probe = self.probe;
        } else {
            self.state.waiters.push_back(Waiter {
                runner_id: self.runner_id,
                demand,
                seen_probe: self.probe,
            });
        }
    }

    pub(super) fn acquire(&mut self, request: &ResourceRequest) -> GlobalCapacityLease {
        let bundle = AdmissionDemand::from_request(request);
        debug_assert!(self.capacity_blocks(bundle).next().is_none());
        debug_assert!(self.has_fair_turn(bundle));
        let demand = bundle.execution;

        let runner_count = self.state.runners.len().max(1);
        let runner_usage = self
            .state
            .runners
            .get(&self.runner_id)
            .map_or(SharedCapacity::default(), |runner| runner.usage);
        let was_borrowed = borrowed(demand, runner_usage, self.authority.limit, runner_count);

        self.state.used.add(demand);
        self.state.peak.cpu = self.state.peak.cpu.max(self.state.used.cpu);
        self.state.peak.blocking = self.state.peak.blocking.max(self.state.used.blocking);
        self.state.peak.network = self.state.peak.network.max(self.state.used.network);
        self.state.peak.extract = self.state.peak.extract.max(self.state.used.extract);
        self.state.peak.reuse_probe = self.state.peak.reuse_probe.max(self.state.used.reuse_probe);
        let runner = self.state.runners.entry(self.runner_id).or_default();
        runner.usage.add(demand);
        runner.peak.cpu = runner.peak.cpu.max(runner.usage.cpu);
        runner.peak.blocking = runner.peak.blocking.max(runner.usage.blocking);
        runner.peak.network = runner.peak.network.max(runner.usage.network);
        runner.peak.extract = runner.peak.extract.max(runner.usage.extract);
        runner.peak.reuse_probe = runner.peak.reuse_probe.max(runner.usage.reuse_probe);
        if was_borrowed {
            self.state.borrow_events = self.state.borrow_events.saturating_add(1);
            runner.borrow_events = runner.borrow_events.saturating_add(1);
        }
        self.state
            .waiters
            .retain(|waiter| !(waiter.runner_id == self.runner_id && waiter.demand == bundle));

        let hdiff_memory = bundle.starts_hdiff.then(|| {
            self.state.hdiff_decoders += 1;
            HdiffMemoryLease {
                _owner: Arc::new(HdiffMemoryLeaseInner(Arc::clone(&self.authority))),
            }
        });
        GlobalCapacityLease {
            hdiff_memory,
            authority: Arc::clone(&self.authority),
            runner_id: self.runner_id,
            demand,
        }
    }

    fn has_fair_turn(&self, demand: AdmissionDemand) -> bool {
        for waiter in &self.state.waiters {
            if !waiter.demand.overlaps(demand) {
                continue;
            }
            if self.capacity_blocks(waiter.demand).next().is_some() {
                continue;
            }
            return waiter.runner_id == self.runner_id;
        }
        true
    }

    fn finish_probe(&mut self) {
        self.state
            .waiters
            .retain(|waiter| waiter.runner_id != self.runner_id || waiter.seen_probe == self.probe);
    }
}

#[derive(Debug)]
pub(super) struct GlobalCapacityLease {
    hdiff_memory: Option<HdiffMemoryLease>,
    authority: Arc<GlobalCapacityAuthority>,
    runner_id: u64,
    demand: SharedCapacity,
}

impl GlobalCapacityLease {
    /// Keep the slot alive through coordinator completion. The worker may
    /// free its decoder before its finish reaches the coordinator, which
    /// must record the release before admitting another decoder in this run.
    #[cfg(feature = "hdiff-patch")]
    pub(super) fn bind_hdiff_memory(&mut self, retained: &mut Option<HdiffMemoryLease>) {
        if let Some(memory) = &self.hdiff_memory {
            debug_assert!(retained.is_none());
            *retained = Some(memory.clone());
        } else {
            debug_assert!(retained.is_some());
            self.hdiff_memory = retained.clone();
        }
    }

    #[cfg(all(test, feature = "hdiff-patch"))]
    pub(super) fn take_hdiff_memory(&mut self) -> Option<HdiffMemoryLease> {
        self.hdiff_memory.take()
    }
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct HdiffMemoryLease {
    _owner: Arc<HdiffMemoryLeaseInner>,
}

#[derive(Debug)]
struct HdiffMemoryLeaseInner(Arc<GlobalCapacityAuthority>);

impl Drop for HdiffMemoryLeaseInner {
    fn drop(&mut self) {
        let mut state = self.0.lock_state();
        state.hdiff_decoders -= 1;
        state.generation = state.generation.wrapping_add(1);
    }
}

impl Drop for GlobalCapacityLease {
    fn drop(&mut self) {
        self.authority.release(self.runner_id, self.demand);
        self.hdiff_memory.take();
    }
}

fn borrowed(
    demand: SharedCapacity,
    usage: SharedCapacity,
    limit: SharedCapacity,
    runners: usize,
) -> bool {
    let soft = |capacity: usize| capacity.div_ceil(runners.max(1));
    (demand.cpu > 0 && usage.cpu >= soft(limit.cpu))
        || (demand.blocking > 0 && usage.blocking >= soft(limit.blocking))
        || (demand.network > 0 && usage.network >= soft(limit.network))
        || (demand.extract > 0 && usage.extract >= soft(limit.extract))
        || (demand.reuse_probe > 0 && usage.reuse_probe >= soft(limit.reuse_probe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_pool::scheduler::routing::NetworkClass;

    fn config(capacity: usize) -> TaskPoolConfig {
        TaskPoolConfig {
            cpu_slots: capacity,
            blocking_slots: capacity,
            network_slots: capacity,
            extract_slots: capacity,
            reuse_queue_limit: capacity,
            ..TaskPoolConfig::default()
        }
    }

    #[cfg(feature = "hdiff-patch")]
    #[test]
    fn decoder_retention_survives_execution_lease_without_blocking_continuation() {
        let authority = GlobalCapacityAuthority::new(&config(1));
        let runner = authority.register();
        let start = ResourceRequest {
            run: RunClass::AsyncIo,
            cpu_on_async: true,
            hdiff_decoder_start: true,
            ..ResourceRequest::default()
        };
        let continuation = ResourceRequest {
            hdiff_decoder_start: false,
            ..start.clone()
        };
        let mut execution = runner.with_admission(|admission| {
            assert!(admission.allows(&start));
            admission.acquire(&start)
        });
        let retained = execution.take_hdiff_memory().unwrap();
        drop(execution);
        runner.with_admission(|admission| {
            assert!(!admission.allows(&start));
            assert!(admission.allows(&continuation));
        });
        drop(retained);
        assert!(runner.with_admission(|admission| admission.allows(&start)));
    }

    #[cfg(feature = "hdiff-patch")]
    #[test]
    fn decoder_waiter_registers_without_claiming_cpu_until_retention_is_available() {
        for traced in [false, true] {
            let authority = GlobalCapacityAuthority::new(&config(1));
            let holder = authority.register();
            let waiter = authority.register();
            let start = ResourceRequest {
                hdiff_decoder_start: true,
                ..cpu()
            };
            let mut execution = holder.with_admission(|a| a.acquire(&start));
            let retained = execution.take_hdiff_memory().unwrap();
            drop(execution);

            waiter.with_admission(|a| {
                if traced {
                    assert_eq!(
                        a.explain_block(&start),
                        [AdmissionBlockReason::HdiffDecoderMemory]
                    );
                } else {
                    assert!(!a.allows(&start));
                }
            });
            let generation = waiter
                .waiting_generation()
                .expect("wait for retained decoder");
            assert!(holder.with_admission(|a| a.allows(&cpu())));
            drop(retained);
            assert_ne!(waiter.waiting_generation(), Some(generation));
            assert!(!holder.with_admission(|a| a.allows(&cpu())));
            assert!(waiter.with_admission(|a| a.allows(&start)));
        }
    }

    #[test]
    fn abandoned_pass_clears_waiters_and_worker_keeps_its_lease() {
        let authority = GlobalCapacityAuthority::new(&config(1));
        let owner = authority.register();
        let idle = authority.register();
        let execution = owner.with_admission(|a| a.acquire(&cpu()));
        let pass = idle.clear_waiters_on_run_exit();
        assert!(!idle.with_admission(|a| a.allows(&cpu())));
        drop(pass);
        assert!(idle.waiting_generation().is_none());

        drop(owner);
        assert_eq!(authority.snapshot().0.cpu, 1);
        drop(execution);
        assert_eq!(authority.snapshot().0, SharedCapacity::default());
        assert!(idle.with_admission(|a| a.allows(&cpu())));
    }

    fn cpu() -> ResourceRequest {
        ResourceRequest {
            run: RunClass::Cpu,
            ..ResourceRequest::default()
        }
    }

    fn network() -> ResourceRequest {
        ResourceRequest {
            run: RunClass::AsyncIo,
            network: Some(NetworkClass::General),
            ..ResourceRequest::default()
        }
    }

    fn cpu_extract() -> ResourceRequest {
        ResourceRequest {
            run: RunClass::Cpu,
            extract: true,
            ..ResourceRequest::default()
        }
    }

    #[test]
    fn odd_capacity_never_creates_slots() {
        for capacity in [1, 3, 5, 7, 11] {
            let authority = GlobalCapacityAuthority::new(&config(capacity));
            let runners = (0..3).map(|_| authority.register()).collect::<Vec<_>>();
            let mut leases = Vec::new();
            for runner in &runners {
                loop {
                    let lease = runner.with_admission(|admission| {
                        admission.allows(&cpu()).then(|| admission.acquire(&cpu()))
                    });
                    let Some(lease) = lease else { break };
                    leases.push(lease);
                }
            }
            assert_eq!(authority.snapshot().0.cpu, capacity);
            assert!(authority.snapshot().1.cpu <= capacity);
            drop(leases);
            assert_eq!(authority.snapshot().0.cpu, 0);
        }
    }

    #[test]
    fn shared_capacity_recovers_idle_half_of_static_partition() {
        let capacity = 8_usize;
        let runners = 2_usize;
        let static_share = capacity.div_ceil(runners);
        assert_eq!(static_share, 4);

        let authority = GlobalCapacityAuthority::new(&config(capacity));
        let _idle = authority.register();
        let busy = authority.register();
        let mut leases = Vec::new();
        for _ in 0..capacity {
            let lease = busy.with_admission(|admission| {
                assert!(admission.allows(&cpu()));
                admission.acquire(&cpu())
            });
            leases.push(lease);
        }
        assert_eq!(authority.snapshot().0.cpu, capacity);
        assert_eq!(static_share * 100 / capacity, 50);
        assert_eq!(authority.snapshot().0.cpu * 100 / capacity, 100);
        drop(leases);
        assert_eq!(authority.snapshot().0, SharedCapacity::default());
    }

    #[test]
    fn idle_capacity_can_be_borrowed_to_hard_limit() {
        let authority = GlobalCapacityAuthority::new(&config(8));
        let _idle = authority.register();
        let busy = authority.register();
        let mut leases = Vec::new();
        for _ in 0..8 {
            leases.push(busy.with_admission(|admission| {
                assert!(admission.allows(&cpu()));
                admission.acquire(&cpu())
            }));
        }
        assert_eq!(authority.snapshot().0.cpu, 8);
        assert!(!busy.with_admission(|admission| admission.allows(&cpu())));
    }

    #[test]
    fn waiter_reclaims_next_released_capacity_without_preemption() {
        let authority = GlobalCapacityAuthority::new(&config(2));
        let borrower = authority.register();
        let waking = authority.register();
        let first = borrower.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        let second = borrower.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        assert!(!waking.with_admission(|admission| admission.allows(&cpu())));
        drop(first);
        assert!(!borrower.with_admission(|admission| admission.allows(&cpu())));
        let reclaimed = waking.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        assert_eq!(authority.snapshot().0.cpu, 2);
        drop((second, reclaimed));
    }

    #[test]
    fn one_slot_waiters_rotate_service() {
        let authority = GlobalCapacityAuthority::new(&config(1));
        let a = authority.register();
        let b = authority.register();
        let first = a.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        assert!(!b.with_admission(|admission| admission.allows(&cpu())));
        drop(first);
        assert!(!a.with_admission(|admission| admission.allows(&cpu())));
        let second = b.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        drop(second);
        assert!(a.with_admission(|admission| admission.allows(&cpu())));
    }

    #[test]
    fn multi_resource_request_is_all_or_nothing() {
        let authority = GlobalCapacityAuthority::new(&config(1));
        let a = authority.register();
        let b = authority.register();
        let extract_holder = a.with_admission(|admission| {
            let request = ResourceRequest {
                run: RunClass::AsyncIo,
                extract: true,
                ..ResourceRequest::default()
            };
            assert!(admission.allows(&request));
            admission.acquire(&request)
        });
        assert!(!b.with_admission(|admission| admission.allows(&cpu_extract())));
        assert_eq!(authority.snapshot().0.cpu, 0);
        assert_eq!(authority.snapshot().0.extract, 1);
        drop(extract_holder);
    }

    #[test]
    fn unrelated_resources_do_not_block_each_other() {
        let authority = GlobalCapacityAuthority::new(&config(1));
        let cpu_runner = authority.register();
        let network_runner = authority.register();
        let cpu_lease = cpu_runner.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        let network_lease = network_runner.with_admission(|admission| {
            assert!(admission.allows(&network()));
            admission.acquire(&network())
        });
        let used = authority.snapshot().0;
        assert_eq!(used.cpu, 1);
        assert_eq!(used.network, 1);
        drop((cpu_lease, network_lease));
    }
    fn mixed_request(bits: u64) -> ResourceRequest {
        ResourceRequest {
            run: if bits & 1 == 0 {
                RunClass::Cpu
            } else {
                RunClass::AsyncIo
            },
            network: (bits & 2 != 0).then_some(NetworkClass::General),
            extract: bits & 4 != 0,
            reuse_probe: bits & 8 != 0,
            ..ResourceRequest::default()
        }
    }

    #[test]
    fn randomized_multi_runner_interleavings_never_create_or_leak_capacity() {
        for runner_count in [2, 3, 8] {
            for seed in [1_u64, 3, 7, 11, 29, 97, 257, 65_537] {
                let authority = GlobalCapacityAuthority::new(&config(7));
                let runners = (0..runner_count)
                    .map(|_| authority.register())
                    .collect::<Vec<_>>();
                let mut leases = (0..runner_count)
                    .map(|_| Vec::<GlobalCapacityLease>::new())
                    .collect::<Vec<_>>();
                let mut state = seed;
                for _ in 0..2_000 {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    let runner_index = (state as usize) % runner_count;
                    if state & 0x10 != 0 && !leases[runner_index].is_empty() {
                        drop(leases[runner_index].pop());
                    } else {
                        let request = mixed_request(state >> 8);
                        if let Some(lease) = runners[runner_index].with_admission(|admission| {
                            admission
                                .allows(&request)
                                .then(|| admission.acquire(&request))
                        }) {
                            leases[runner_index].push(lease);
                        }
                    }
                    let (used, peak) = authority.snapshot();
                    for value in [
                        used.cpu,
                        used.blocking,
                        used.network,
                        used.extract,
                        used.reuse_probe,
                    ] {
                        assert!(value <= 7, "runner_count={runner_count} seed={seed}");
                    }
                    for value in [
                        peak.cpu,
                        peak.blocking,
                        peak.network,
                        peak.extract,
                        peak.reuse_probe,
                    ] {
                        assert!(value <= 7, "runner_count={runner_count} seed={seed}");
                    }
                }
                drop(leases);
                assert_eq!(authority.snapshot().0, SharedCapacity::default());
            }
        }
    }

    #[test]
    fn runner_arrival_and_departure_preserve_accounting() {
        let authority = GlobalCapacityAuthority::new(&config(3));
        let a = authority.register();
        let b = authority.register();
        let a1 = a.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        let b1 = b.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        let c = authority.register();
        let c1 = c.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        assert_eq!(authority.snapshot().0.cpu, 3);
        assert!(!a.with_admission(|admission| admission.allows(&cpu())));
        drop(b1);
        drop(b);
        assert_eq!(authority.snapshot().0.cpu, 2);
        drop((a1, c1));
        assert_eq!(authority.snapshot().0, SharedCapacity::default());
    }

    #[test]
    fn capacity_metrics_record_borrowing_denials_and_exact_release() {
        let authority = GlobalCapacityAuthority::new(&config(2));
        let _idle = authority.register();
        let busy = authority.register();
        let first = busy.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        let second = busy.with_admission(|admission| {
            assert!(admission.allows(&cpu()));
            admission.acquire(&cpu())
        });
        assert!(!busy.with_admission(|admission| admission.allows(&cpu())));
        let metrics = busy.metrics();
        assert_eq!(metrics.cpu_capacity, 2);
        assert_eq!(metrics.global_cpu_peak, 2);
        assert_eq!(metrics.runner_cpu_peak, 2);
        assert!(metrics.borrow_events >= 1);
        assert!(metrics.global_borrow_events >= metrics.borrow_events);
        assert!(metrics.admission_denials >= 1);
        assert!(metrics.global_admission_denials >= metrics.admission_denials);
        drop((first, second));
        assert_eq!(authority.snapshot().0.cpu, 0);
    }

    #[test]
    #[ignore = "M2 synthetic contention probe; run explicitly with --ignored --nocapture"]
    fn m2_global_capacity_contention_probe() {
        use std::sync::{Arc, Barrier};
        use std::thread;
        use std::time::Instant;

        const ITERATIONS: usize = 10_000;
        for runner_count in [1, 2, 4, 8] {
            let authority = GlobalCapacityAuthority::new(&config(runner_count));
            let runners = (0..runner_count)
                .map(|_| authority.register())
                .collect::<Vec<_>>();
            let barrier = Arc::new(Barrier::new(runner_count + 1));
            let started = Instant::now();
            thread::scope(|scope| {
                for runner in runners {
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        for _ in 0..ITERATIONS {
                            let lease = runner.with_admission(|admission| {
                                assert!(admission.allows(&cpu()));
                                admission.acquire(&cpu())
                            });
                            drop(lease);
                        }
                    });
                }
                barrier.wait();
            });
            let elapsed = started.elapsed();
            let operations = runner_count * ITERATIONS;
            eprintln!(
                "M2_GLOBAL_CAPACITY_BENCH runners={runner_count} operations={operations} elapsed_ns={} ns_per_acquire_release={} contention_events={}",
                elapsed.as_nanos(),
                elapsed.as_nanos() / operations as u128,
                authority.contention_count(),
            );
            assert_eq!(authority.snapshot().0, SharedCapacity::default());
        }
    }
}
