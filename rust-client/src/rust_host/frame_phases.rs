//! A shared frame order for the root VM and Actor VMs.
#[path = "local_physics.rs"]
pub(crate) mod local_physics;

/// The last frame's measured times (seconds), read by Stats.FrameTime, HeartbeatTime
/// and PhysicsStepTime and their *Ms twins. Roblox measures these every frame (a
/// server read 0.12 ms then 0.11 ms for HeartbeatTime); constants never happen there.
#[derive(Clone, Copy, Default)]
struct FrameStats {
    frame: f64,
    heartbeat: f64,
    physics: f64,
}

pub(crate) fn install_world(ctx: &world::WorldRef) {
    local_physics::install_world(ctx);
    for key in ["FrameTime", "HeartbeatTime", "HeartbeatTimeMs", "PhysicsStepTime", "PhysicsStepTimeMs"] {
        world::register_keyed_getter(ctx, key, frame_stat);
    }
}

fn frame_stat(lua: &Lua, ctx: &world::WorldRef, id: &str, key: &str) -> mlua::Result<Option<Value>> {
    if ctx.borrow().nodes.class_name(id) != Some("Stats") {
        return Ok(None);
    }
    let Some(stats) = lua.app_data_ref::<FrameStats>().map(|s| *s) else {
        return Ok(None);
    };
    Ok(Some(Value::Number(match key {
        "FrameTime" => stats.frame,
        "HeartbeatTime" => stats.heartbeat,
        "HeartbeatTimeMs" => stats.heartbeat * 1000.0,
        "PhysicsStepTime" => stats.physics,
        "PhysicsStepTimeMs" => stats.physics * 1000.0,
        _ => return Ok(None),
    })))
}

use super::{movement, playback, scheduler, signals, world};
use mlua::{Lua, MultiValue, Thread, Value};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const DEFAULT_FPS_CAP: f64 = 60.0;
const MAX_FPS_CAP: f64 = 10_000.0;

#[derive(Clone)]
struct FpsCapRef(Rc<RefCell<FpsCapState>>);

struct FpsCapState {
    configured: f64,
    enforced_interval: Option<f64>,
    shared_bits: Arc<AtomicU64>,
}

impl Default for FpsCapState {
    fn default() -> Self {
        Self {
            configured: DEFAULT_FPS_CAP,
            enforced_interval: None,
            shared_bits: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }
}

pub(crate) fn install(lua: &Lua) -> mlua::Result<()> {
    let state = Rc::new(RefCell::new(FpsCapState::default()));
    lua.set_app_data(FpsCapRef(state.clone()));
    let globals = lua.globals();

    let set_state = state.clone();
    let set_fps = lua.create_function(move |_, value: Value| {
        let raw = match value {
            Value::Integer(n) => n as f64,
            Value::Number(n) => n,
            _ => {
                return Err(mlua::Error::RuntimeError(
                    "setfpscap expects a non-negative finite number".into(),
                ))
            }
        };
        if !raw.is_finite() || raw < 0.0 {
            return Err(mlua::Error::RuntimeError(
                "setfpscap expects a non-negative finite number".into(),
            ));
        }
        let mut guard = set_state.borrow_mut();
        if raw == 0.0 {
            guard.configured = 0.0;
            guard.enforced_interval = None;
            guard.shared_bits.store(0.0f64.to_bits(), Ordering::Release);
        } else {
            let clamped = raw.min(MAX_FPS_CAP);
            guard.configured = clamped;
            guard.enforced_interval = Some(1.0 / clamped);
            guard
                .shared_bits
                .store(clamped.to_bits(), Ordering::Release);
        }
        Ok(())
    })?;
    super::closures::mark_executor_closure(lua, &set_fps)?;
    globals.set("setfpscap", set_fps)?;

    let get_fps = lua.create_function(move |_, ()| Ok(state.borrow().configured))?;
    super::closures::mark_executor_closure(lua, &get_fps)?;
    globals.set("getfpscap", get_fps)?;
    local_physics::install(lua)?;
    Ok(())
}

pub(crate) fn fps_cap_handle(lua: &Lua) -> Option<Arc<AtomicU64>> {
    lua.app_data_ref::<FpsCapRef>()
        .map(|state| state.0.borrow().shared_bits.clone())
}

fn enforced_interval(lua: &Lua) -> Option<f64> {
    lua.app_data_ref::<FpsCapRef>()
        .and_then(|state| state.0.borrow().enforced_interval)
}

#[derive(Default)]
struct Timings(std::collections::BTreeMap<&'static str, crate::stage_timing::StageTiming>);
fn observe(lua: &Lua, name: &'static str, started: Instant) {
    if lua.app_data_ref::<Timings>().is_none() { lua.set_app_data(Timings::default()); }
    lua.app_data_mut::<Timings>().unwrap().0.entry(name).or_default().observe(started);
}
pub(crate) fn timings(lua: &Lua) -> serde_json::Value {
    lua.app_data_ref::<Timings>().map_or(serde_json::Value::Null, |v| serde_json::json!(v.0))
}

#[derive(Default)]
struct FrameAdmission {
    callbacks: Vec<(Thread, u64)>,
    elapsed: f64,
    /// Time owed to (positive) or borrowed from (negative) the FPS cap's interval by
    /// earlier frames. Polls arrive about one interval apart with timer jitter; requiring
    /// a full interval each time skipped every frame that came a little early (about half
    /// of them at 120 FPS), so frames may come up to `cap_tolerance` early and the
    /// difference is paid back, keeping the average at the cap.
    credit: f64,
    frame_in_progress: bool,
}

impl FrameAdmission {
    fn finish_pending_frame(&mut self, lua: &Lua, scheduler: &scheduler::SchedulerRef) {
        self.callbacks.retain(|(thread, yields)| {
            scheduler::frame_callback_unfinished(scheduler, thread, *yields)
        });
        if self.frame_in_progress && self.callbacks.is_empty() {
            self.frame_in_progress = false;
            super::drawing::end_frame(lua);
        }
    }
}

/// How early a capped frame may run: 15% of the interval, at most 2.5 ms.
fn cap_tolerance(interval: f64) -> f64 {
    (interval * 0.15).min(0.0025)
}

pub(crate) fn step(
    lua: &Lua,
    ctx: &world::WorldRef,
    scheduler: &scheduler::SchedulerRef,
    started: Instant,
    elapsed: f64,
    budget: Duration,
) -> mlua::Result<scheduler::StepReport> {
    let mut admission = lua.remove_app_data::<FrameAdmission>().unwrap_or_default();
    admission.elapsed += elapsed;
    admission.credit += elapsed;
    admission.finish_pending_frame(lua, scheduler);
    if !admission.callbacks.is_empty()
        || enforced_interval(lua).is_some_and(|min_dt| admission.credit < min_dt - cap_tolerance(min_dt))
    {
        // VM preemption is not a script yield. Finish the already admitted
        // frame (or wait for the configured FPS interval) before producing
        // another batch; ordinary jobs still advance.
        let report = scheduler::step(lua, scheduler, Instant::now(), budget);
        admission.finish_pending_frame(lua, scheduler);
        lua.set_app_data(admission);
        return Ok(report);
    }
    let elapsed = admission.elapsed;
    let credit = enforced_interval(lua).map_or(0.0, |min_dt| {
        (admission.credit - min_dt).clamp(-cap_tolerance(min_dt), min_dt)
    });
    let callbacks = RefCell::new(Vec::new());
    let stage = Instant::now();
    let frame_started = stage;
    super::bindables::prune_inactive_callers(lua);
    super::remotes::prune_inactive_callers(lua, ctx)?;
    world::resolve_instance_handle_waiters(lua, ctx)?;
    if !world::uses_actor_namespace(ctx) {
        super::camera::ensure_current_camera(lua, ctx)?;
    }
    let service = ctx.borrow().services.get("RunService").cloned();
    let fire = |events: &[&str]| -> mlua::Result<()> {
        if let Some(id) = &service {
            for event in events {
                let args = if *event == "Stepped" {
                    MultiValue::from_vec(vec![
                        Value::Number(started.elapsed().as_secs_f64()),
                        Value::Number(elapsed),
                    ])
                } else {
                    MultiValue::from_vec(vec![Value::Number(elapsed)])
                };
                callbacks.borrow_mut().extend(scheduler::frame_callback_batch(scheduler, || {
                    signals::fire(lua, ctx, id, event, args)
                })?);
            }
        }
        Ok(())
    };
    // Reserve execution time for every phase. Unused time carries forward,
    // but a native callback that overruns its slice cannot starve later queues.
    // Keep accounting actual execution time in the returned report.
    observe(lua, "prepare", stage);
    let stage = Instant::now();
    // Frame signal batches (RenderStepped, Stepped, Heartbeat) are where game
    // scripts do their per-frame work; give each phase half the slice so a
    // large connection count finishes instead of aborting mid-callback.
    let reserved = budget / 2;
    let animation = scheduler::step_phase(lua, scheduler, reserved, || fire(&["PreAnimation"]))?;
    observe(lua, "pre_animation", stage);
    let stage = Instant::now();
    playback::step(lua, ctx, elapsed)?;
    observe(lua, "playback", stage);
    let stage = Instant::now();
    let remaining = budget.saturating_sub(animation.execution_time.min(reserved));
    let simulation_allowance = remaining.saturating_sub(reserved);
    let simulation = scheduler::step_phase(lua, scheduler, simulation_allowance, || {
        fire(&["PreSimulation", "Stepped"])
    })?;
    observe(lua, "pre_simulation", stage);
    let physics_started = Instant::now();
    local_physics::step_auto(lua, ctx, elapsed)?;
    let physics_time = physics_started.elapsed().as_secs_f64();
    let stage = Instant::now();
    movement::flush_joint_poses(lua, ctx)?;
    observe(lua, "joints", stage);
    let stage = Instant::now();
    world::refresh_derived_properties(lua)?;
    observe(lua, "derived_properties", stage);
    let stage = Instant::now();
    fire(&["PostSimulation", "Heartbeat", "PreRender", "RenderStepped"])?;
    callbacks
        .borrow_mut()
        .extend(scheduler::frame_callback_batch(scheduler, || {
            super::render_steps::replay(lua, elapsed)
        })?);
    observe(lua, "post_signals", stage);
    let stage = Instant::now();
    let mut result = scheduler::step(
        lua,
        scheduler,
        Instant::now(),
        remaining.saturating_sub(simulation.execution_time.min(simulation_allowance)),
    );
    observe(lua, "ordinary_tasks", stage);
    for phase in [animation, simulation] {
        result.execution_time += phase.execution_time;
        result.resumed += phase.resumed;
        result.completed += phase.completed;
        result.preempted += phase.preempted;
        result.errors.extend(phase.errors);
    }
    lua.set_app_data(FrameStats {
        frame: elapsed,
        heartbeat: frame_started.elapsed().as_secs_f64(),
        physics: physics_time,
    });
    let mut pending_callbacks = callbacks.into_inner();
    pending_callbacks.retain(|(thread, yields)| {
        scheduler::frame_callback_unfinished(scheduler, thread, *yields)
    });
    let frame_in_progress = !pending_callbacks.is_empty();
    lua.set_app_data(FrameAdmission {
        callbacks: pending_callbacks,
        elapsed: 0.0,
        credit,
        frame_in_progress,
    });
    if !frame_in_progress {
        super::drawing::end_frame(lua);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc, time::Duration};
    #[test]
    fn unfinished_frame_callbacks_drain_before_admitting_another_frame() {
        let lua = Lua::new();
        let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
        scheduler::install(&lua, &scheduler).unwrap();
        let ctx = Rc::new(RefCell::new(world::World::from_snapshot(&serde_json::json!({
            "version":1,"sequence":0,"services":{"RunService":"run"},"nodes":[
                {"id":"game","class_name":"DataModel","name":"game"},
                {"id":"run","class_name":"RunService","name":"RunService","parent":"game"}
            ]
        }), None).unwrap()));
        super::super::install_bindings(&lua, &ctx).unwrap();
        lua.globals().set("native_work", lua.create_function(|_, ()| {
            std::thread::sleep(Duration::from_millis(3)); Ok(())
        }).unwrap()).unwrap();
        lua.load(r#"
            counts={}; ordinary=0
            for i=1,8 do
                counts[i]=0
                game:GetService('RunService').PreSimulation:Connect(function()
                    native_work(); counts[i]+=1
                end)
            end
            task.spawn(function() ordinary=ordinary+1 end)
        "#).exec().unwrap();
        for _ in 0..50 {
            let report = step(&lua,&ctx,&scheduler,Instant::now(),0.01,Duration::from_millis(2)).unwrap();
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            assert!(scheduler::snapshot(&scheduler).active_tasks <= 9);
        }
        lua.load("assert(ordinary==1); for _,n in counts do assert(n>=3) end").exec().unwrap();
    }

    #[test]
    fn voluntarily_yielding_frame_callbacks_do_not_hold_frame_admission() {
        let lua = Lua::new();
        let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
        scheduler::install(&lua, &scheduler).unwrap();
        let ctx = Rc::new(RefCell::new(world::World::from_snapshot(&serde_json::json!({
            "version":1,"sequence":0,"services":{"RunService":"run"},"nodes":[
                {"id":"game","class_name":"DataModel","name":"game"},
                {"id":"run","class_name":"RunService","name":"RunService","parent":"game"}
            ]
        }), None).unwrap()));
        super::super::install_bindings(&lua,&ctx).unwrap();
        lua.load("count=0; game:GetService('RunService').Heartbeat:Connect(function() count+=1; task.wait(10) end)")
            .exec().unwrap();
        for _ in 0..4 {
            let report=step(&lua,&ctx,&scheduler,Instant::now(),0.01,Duration::from_millis(20)).unwrap();
            assert!(report.errors.is_empty());
        }
        lua.load("assert(count==4)").exec().unwrap();
    }

    #[test]
    fn native_phase_overrun_does_not_starve_ordinary_tasks_or_heartbeat() {
        let lua = Lua::new();
        let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
        scheduler::install(&lua, &scheduler).unwrap();
        let ctx = Rc::new(RefCell::new(world::World::from_snapshot(&serde_json::json!({
            "version":1,"sequence":0,"services":{"RunService":"run"},"nodes":[
                {"id":"game","class_name":"DataModel","name":"game"},
                {"id":"run","class_name":"RunService","name":"RunService","parent":"game"}
            ]
        }), None).unwrap()));
        super::super::install_bindings(&lua, &ctx).unwrap();
        lua.globals().set("native_overrun", lua.create_function(|_, ()| {
            // A native engine call cannot be interrupted mid-call. Deliberately
            // exceed the whole frame slice to exercise the starvation case.
            std::thread::sleep(Duration::from_millis(20));
            Ok(())
        }).unwrap()).unwrap();
        lua.load(r#"
            ordinary_count=0; simulation_count=0; heartbeat_count=0
            local run=game:GetService('RunService')
            run.PreAnimation:Connect(native_overrun)
            run.PreSimulation:Connect(function() simulation_count+=1 end)
            run.Heartbeat:Connect(function() heartbeat_count+=1 end)
            task.spawn(function() ordinary_count+=1 end)
        "#).exec().unwrap();
        let report = step(&lua, &ctx, &scheduler, Instant::now(), 1.0/60.0,
            Duration::from_millis(6)).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.execution_time >= Duration::from_millis(20));
        lua.load("assert(ordinary_count==1); assert(simulation_count==1); assert(heartbeat_count==1)")
            .exec().unwrap();
    }

    #[test]
    fn phase_callbacks_do_not_wake_ordinary_waiters_early() {
        let lua = Lua::new();
        let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
        scheduler::install(&lua, &scheduler).unwrap();
        lua.load("order={};task.defer(function() table.insert(order,'ordinary') end);task.delay(0,function() table.insert(order,'sleeper') end)").exec().unwrap();
        scheduler::step_phase(&lua, &scheduler, Duration::from_millis(30), || {
            scheduler::enqueue(
                &lua,
                lua.load("table.insert(order,'phase')").into_function()?,
                MultiValue::new(),
            )?;
            Ok(())
        })
        .unwrap();
        lua.load("assert(table.concat(order,',')=='phase')")
            .exec()
            .unwrap();
        scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(30));
        lua.load("assert(table.concat(order,',')=='phase,ordinary,sleeper')")
            .exec()
            .unwrap();
    }
    #[test]
    fn phase_enqueue_failure_restores_existing_and_partial_callback_queues() {
        let lua = Lua::new();
        let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
        scheduler::install(&lua, &scheduler).unwrap();
        lua.load(
            "count=0;task.defer(function() count+=1 end);task.delay(0,function() count+=10 end)",
        )
        .exec()
        .unwrap();
        let result = scheduler::step_phase(&lua, &scheduler, Duration::ZERO, || {
            scheduler::enqueue(
                &lua,
                lua.load("count+=100").into_function()?,
                MultiValue::new(),
            )?;
            Err(mlua::Error::RuntimeError("enqueue failed".into()))
        });
        assert!(result.is_err());
        assert_eq!(scheduler::snapshot(&scheduler).active_tasks, 3);
        scheduler::step(&lua, &scheduler, Instant::now(), Duration::from_millis(30));
        lua.load("assert(count==111)").exec().unwrap();
    }

    #[test]
    fn fps_cap_validates_inputs_paces_frames_and_keeps_ordinary_tasks_live() {
        let lua = Lua::new();
        let scheduler = Rc::new(RefCell::new(scheduler::Scheduler::new()));
        scheduler::install(&lua, &scheduler).unwrap();
        let ctx = Rc::new(RefCell::new(
            world::World::from_snapshot(
                &serde_json::json!({
                    "version":1,"sequence":0,"services":{"RunService":"run"},"nodes":[
                        {"id":"game","class_name":"DataModel","name":"game"},
                        {"id":"run","class_name":"RunService","name":"RunService","parent":"game"}
                    ]
                }),
                None,
            )
            .unwrap(),
        ));
        super::super::install_bindings(&lua, &ctx).unwrap();
        lua.load(
            r#"
            assert(getfpscap() == 60)
            assert(isexecutorclosure(setfpscap) and isexecutorclosure(getfpscap))
            assert(not pcall(setfpscap, -1))
            assert(not pcall(setfpscap, 0/0))
            assert(not pcall(setfpscap, math.huge))
            assert(not pcall(setfpscap, "60"))
            frames = 0
            last_dt = 0
            game:GetService("RunService").RenderStepped:Connect(function(dt)
                frames += 1
                last_dt = dt
            end)
            setfpscap(20)
            assert(getfpscap() == 20)
        "#,
        )
        .exec()
        .unwrap();

        let started = Instant::now();
        lua.load("spawned = 0; task.spawn(function() spawned += 1 end)")
            .exec()
            .unwrap();
        // 20 ms + 20 ms < 50 ms (20 FPS): ordinary tasks advance immediately, frame waits.
        step(&lua, &ctx, &scheduler, started, 0.02, Duration::from_millis(20)).unwrap();
        lua.load("assert(spawned == 1 and frames == 0)").exec().unwrap();
        step(&lua, &ctx, &scheduler, started, 0.02, Duration::from_millis(20)).unwrap();
        lua.load("assert(frames == 0)").exec().unwrap();
        // Crossing 50 ms admits the frame with the accumulated delta.
        step(&lua, &ctx, &scheduler, started, 0.015, Duration::from_millis(20)).unwrap();
        lua.load("assert(frames == 1 and math.abs(last_dt - 0.055) < 1e-6)")
            .exec()
            .unwrap();

        // Uncapping (`0`) removes the interval gate immediately.
        lua.load("setfpscap(0); assert(getfpscap() == 0)").exec().unwrap();
        assert_eq!(
            f64::from_bits(fps_cap_handle(&lua).unwrap().load(Ordering::Acquire)),
            0.0
        );
        step(&lua, &ctx, &scheduler, started, 0.001, Duration::from_millis(20)).unwrap();
        lua.load("assert(frames == 2)").exec().unwrap();
    }
}
