use super::{
    errors,
    scheduler::{self, Scheduler},
    signals,
    world::{World, WorldRef},
};
use mlua::{Lua, MultiValue, Value};
use serde_json::json;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

fn fixture() -> (Lua, WorldRef, scheduler::SchedulerRef) {
    let lua = Lua::new();
    let snapshot = json!({"version":1,"sequence":0,"nodes":[]});
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let sched = Rc::new(RefCell::new(Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    errors::install(&lua).unwrap();
    signals::install(&lua, &world).unwrap();
    (lua, world, sched)
}

fn tick(lua: &Lua, sched: &scheduler::SchedulerRef) -> scheduler::StepReport {
    scheduler::step(lua, sched, Instant::now(), Duration::from_millis(100))
}

#[test]
fn cancelled_signal_waiters_cannot_resume_on_delivery_or_destruction() {
    for delivery in ["native", "compatibility", "destroy"] {
        let (lua, world, sched) = fixture();
        let signal = signals::signal(&lua, &world, "cancelled", "event").unwrap();
        lua.globals().set("event", signal).unwrap();
        lua.load("resumed=0; thread=task.spawn(function() event:Wait(); resumed+=1 end)")
            .exec().unwrap();
        assert!(tick(&lua, &sched).errors.is_empty());
        lua.load("task.cancel(thread)").exec().unwrap();
        match delivery {
            "native" => signals::fire(&lua, &world, "cancelled", "event", MultiValue::new()).unwrap(),
            "compatibility" => lua.load("firesignal(event)").exec().unwrap(),
            _ => { signals::cleanup_instance(&lua, &world, "cancelled").unwrap(); }
        }
        let report = tick(&lua, &sched);
        assert!(report.errors.is_empty(), "{delivery}: {:?}", report.errors);
        assert_eq!(lua.globals().get::<i64>("resumed").unwrap(), 0, "{delivery}");
        assert_eq!(signals::diagnostics(&lua).unwrap().waiting_coroutines, 0);
    }
}

#[test]
fn cancelled_signal_waiters_release_slots_without_losing_connected_callbacks() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "capacity", "event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load("resumed=0; callbacks=0; event:Connect(function() callbacks+=1 end); function start() thread=task.spawn(function() event:Wait(); resumed+=1 end) end; function stop() task.cancel(thread) end")
        .exec().unwrap();
    let start: mlua::Function = lua.globals().get("start").unwrap();
    let stop: mlua::Function = lua.globals().get("stop").unwrap();
    for _ in 0..4098 {
        start.call::<()>(()).unwrap();
        let report = tick(&lua, &sched);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        stop.call::<()>(()).unwrap();
    }
    start.call::<()>(()).unwrap();
    assert!(tick(&lua, &sched).errors.is_empty());
    signals::fire(&lua, &world, "capacity", "event", MultiValue::new()).unwrap();
    let report = tick(&lua, &sched);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(lua.globals().get::<i64>("resumed").unwrap(), 1);
    assert_eq!(lua.globals().get::<i64>("callbacks").unwrap(), 1);
}

// Roblox (checked): an event's handlers run newest connection first.
#[test]
fn callbacks_are_queued_newest_first_and_receive_the_exact_tuple() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "local:source", "event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(r##"
        received = {}
        event:Connect(function(a, b, c) table.insert(received, "first"); received.a=a; received.b=b; received.c=c end)
        event:Connect(function() table.insert(received, "second") end)
    "##).exec().unwrap();
    let args: MultiValue = lua.load("return 'x', nil, 7").eval().unwrap();
    signals::fire(&lua, &world, "local:source", "event", args).unwrap();
    assert_eq!(tick(&lua, &sched).resumed, 2);
    assert_eq!(
        lua.load("return received[1], received[2], received.a, received.b, received.c")
            .eval::<(String, String, String, mlua::Value, i64)>()
            .unwrap(),
        (
            "second".into(),
            "first".into(),
            "x".into(),
            mlua::Value::Nil,
            7
        )
    );
}

#[test]
fn signal_diagnostics_count_live_listeners_and_waiters_only() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "stats", "event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load("event:Connect(function() end); task.spawn(function() event:Wait() end)")
        .exec()
        .unwrap();
    tick(&lua, &sched);
    let snapshot = signals::diagnostics(&lua).unwrap();
    assert_eq!(snapshot.active_signal_keys, 1);
    assert_eq!(snapshot.active_connections, 1);
    assert_eq!(snapshot.waiting_coroutines, 1);
    // Only a memory guard now; Roblox has no practical per-signal limit.
    assert_eq!(snapshot.connection_limit_per_signal, 1 << 20);

    signals::fire(&lua, &world, "stats", "event", MultiValue::new()).unwrap();
    tick(&lua, &sched);
    let snapshot = signals::diagnostics(&lua).unwrap();
    assert_eq!(snapshot.waiting_coroutines, 0);
    assert_eq!(snapshot.active_connections, 1);
    signals::cleanup_instance(&lua, &world, "stats").unwrap();
    let snapshot = signals::diagnostics(&lua).unwrap();
    assert_eq!(snapshot.active_connections, 0);
    assert_eq!(snapshot.destroyed_instances, 1);
}

#[test]
fn once_disconnect_and_enabled_properties_have_expected_lifecycle() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "opaque", "tick").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(
        r#"
        calls = 0
        once_connection = event:Once(function() calls += 1 end)
        ordinary = event:Connect(function() calls += 10 end)
        ordinary.Enabled = false
        assert(ordinary.Connected == true and ordinary.Enabled == false)
    "#,
    )
    .exec()
    .unwrap();
    signals::fire(&lua, &world, "opaque", "tick", MultiValue::new()).unwrap();
    assert_eq!(tick(&lua, &sched).resumed, 1);
    assert_eq!(
        lua.load("return calls, once_connection.Connected, ordinary.Connected")
            .eval::<(i64, bool, bool)>()
            .unwrap(),
        (1, false, true)
    );
    lua.load("ordinary:Disconnect(); assert(not ordinary.Connected)")
        .exec()
        .unwrap();
    signals::fire(&lua, &world, "opaque", "tick", MultiValue::new()).unwrap();
    assert_eq!(tick(&lua, &sched).resumed, 0);
    assert_eq!(lua.globals().get::<i64>("calls").unwrap(), 1);
}

#[test]
fn wait_parks_and_resumes_a_local_coroutine_with_all_event_values() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "opaque", "waitable").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(
        r##"
        waited = nil
        task.defer(function()
            local a, b, c = event:Wait()
            waited = {a, b, c, n=select("#", a, b, c)}
        end)
    "##,
    )
    .exec()
    .unwrap();
    assert_eq!(tick(&lua, &sched).resumed, 1);
    assert_eq!(
        lua.load("return waited == nil").eval::<bool>().unwrap(),
        true
    );
    let args: MultiValue = lua.load("return 'wake', nil, 9").eval().unwrap();
    signals::fire(&lua, &world, "opaque", "waitable", args).unwrap();
    assert_eq!(tick(&lua, &sched).resumed, 1);
    assert_eq!(
        lua.load("return waited[1], waited[2], waited[3], waited.n")
            .eval::<(String, mlua::Value, i64, i64)>()
            .unwrap(),
        ("wake".into(), mlua::Value::Nil, 9, 3)
    );
}

#[test]
fn host_owned_connections_can_be_cleaned_up_without_touching_other_listeners() {
    let (lua, world, sched) = fixture();
    let callback: mlua::Function = lua
        .load("return function() owned=owned+1 end")
        .eval()
        .unwrap();
    lua.globals().set("owned", 0).unwrap();
    signals::connect_owned(&lua, &world, "x", "y", callback, "job-1", false).unwrap();
    let signal = signals::signal(&lua, &world, "x", "y").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load("event:Connect(function() local_listener=1 end)")
        .exec()
        .unwrap();
    assert_eq!(signals::cleanup_owner(&lua, "job-1").unwrap(), 1);
    signals::fire(&lua, &world, "x", "y", MultiValue::new()).unwrap();
    assert_eq!(tick(&lua, &sched).resumed, 1);
    assert_eq!(
        lua.load("return owned, local_listener")
            .eval::<(i64, i64)>()
            .unwrap(),
        (0, 1)
    );
}

#[test]
fn instance_cleanup_disconnects_callbacks_and_wakes_waiters() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "removed", "event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(
        r#"
        callback_ran = false
        connection = event:Connect(function() callback_ran = true end)
        task.spawn(function()
            local packed = table.pack(event:Wait())
            wait_result_count = packed.n
        end)
    "#,
    )
    .exec()
    .unwrap();
    tick(&lua, &sched);
    assert_eq!(
        signals::cleanup_instance(&lua, &world, "removed").unwrap(),
        1
    );
    tick(&lua, &sched);
    assert_eq!(
        lua.load("return connection.Connected, wait_result_count, #event:GetConnections()")
            .eval::<(bool, i64, i64)>()
            .unwrap(),
        (false, 0, 0)
    );
    // Connecting after cleanup is still allowed (the engine does not throw);
    // the handler just stays dormant.
    lua.load(
        r#"
        local ok = pcall(function() event:Connect(function() end) end)
        cleanup_rejects_connection = ok
    "#,
    )
    .exec()
    .unwrap();
    assert!(lua.globals().get::<bool>("cleanup_rejects_connection").unwrap());
}

#[test]
fn compatibility_globals_preserve_order_args_and_native_only_connections() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "compat-source", "Changed").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(
        r#"
        calls = {}
        first = event:Connect(function(a,b,c)
            table.insert(calls, "first")
            first_args = {a=a,b=b,c=c}
        end)
        second = event:Once(function() table.insert(calls, "second") end)
    "#,
    )
    .exec()
    .unwrap();
    let native_id =
        signals::connect_native(&lua, &world, "compat-source", "Changed", "engine-idle").unwrap();
    lua.load(r#"
        local connections = getconnections(event)
        assert(#connections == 3)
        assert(connections[1].Connected and not connections[1].LuaConnection)
        assert(connections[1].Function == nil)
        assert(connections[2].Connected and connections[2].LuaConnection and type(connections[2].Function) == "function")
        firesignal(event, "payload", nil, 7)
        assert(#calls == 0)
    "#).exec().unwrap();
    let report = tick(&lua, &sched);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.resumed, 2);
    assert_eq!(
        lua.load(r#"return calls[1], calls[2], first_args.a, first_args.b, first_args.c"#)
            .eval::<(String, String, String, Value, i64)>()
            .unwrap(),
        // Roblox (checked): newest connection first.
        (
            "second".into(),
            "first".into(),
            "payload".into(),
            Value::Nil,
            7
        )
    );
    lua.load(
        r#"
        local connections = getconnections(event)
        assert(#connections == 2)
        assert(connections[1].Function == nil and not connections[1].LuaConnection)
        connections[1]:Disable()
        assert(not connections[1].Enabled)
        connections[1]:Enable()
        assert(connections[1].Enabled)
        assert(connections[1].Connected)
        connections[1]:Disconnect()
        assert(not connections[1].Connected)
    "#,
    )
    .exec()
    .unwrap();
    assert_eq!(
        signals::owned_status(&lua, &world, "compat-source", "Changed", "engine-idle").unwrap(),
        None
    );
    assert!(
        signals::disconnect_owned(&lua, &world, "compat-source", "Changed", "engine-idle").is_ok()
    );
    let _ = native_id;
}

#[test]
fn compatibility_firesignal_resumes_waiters_and_ignores_native_only_records() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "compat-wait", "Event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(
        r#"
        wait_result = nil
        task.spawn(function()
            local a,b = event:Wait()
            wait_result = {a=a,b=b}
        end)
    "#,
    )
    .exec()
    .unwrap();
    tick(&lua, &sched);
    signals::connect_native(&lua, &world, "compat-wait", "Event", "native-only").unwrap();
    lua.load("firesignal(event, 'ready', nil)").exec().unwrap();
    tick(&lua, &sched);
    assert_eq!(
        lua.load("return wait_result.a, wait_result.b")
            .eval::<(String, Value)>()
            .unwrap(),
        ("ready".into(), Value::Nil)
    );
    assert_eq!(
        lua.load("local c=getconnections(event); return #c,c[1].Function,c[1].LuaConnection")
            .eval::<(i64, Value, bool)>()
            .unwrap(),
        (1, Value::Nil, false)
    );
}

#[test]
fn firesignal_isolates_call_stack_and_preserves_gui_and_property_callbacks() {
    let (lua, world, sched) = fixture();
    super::world::install(&lua, &world).unwrap();
    lua.load(
        r#"
        local button = Instance.new("TextButton")
        assert(type(debug.info) == "function")
        marker = {}
        received, received_text, caller_visible = nil, nil, false
        button.MouseButton1Click:Connect(function(value, text)
            received, received_text = value, text
            for level = 1, 16 do
                local ok, fn = pcall(debug.info, level, "f")
                assert(ok, "debug.info failed to inspect a live callback frame")
                if fn == nil then break end
                if fn == fire_caller then caller_visible = true end
            end
        end)
        fire_caller = function()
            firesignal(button.MouseButton1Click, marker, "2")
        end
        fire_caller()
        assert(received == nil)

        local part = Instance.new("Part", workspace)
        changed = false
        part:GetPropertyChangedSignal("Position"):Connect(function() changed = true end)
        firesignal(part:GetPropertyChangedSignal("Position"))
        assert(not changed)
        "#,
    )
    .exec()
    .unwrap();
    let report = tick(&lua, &sched);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.resumed, 2);
    lua.load("assert(received == marker and received_text == '2'); assert(not caller_visible, 'firesignal caller leaked into callback stack'); assert(changed)")
        .exec()
        .unwrap();
}

#[test]
fn getconnections_reenabled_listener_receives_later_child_added_event() {
    let (lua, world, sched) = fixture();
    super::world::install(&lua, &world).unwrap();
    lua.load(
        r#"
        local folder = Instance.new("Folder")
        calls = 0
        folder.ChildAdded:Connect(function() calls += 1 end)
        local connection = getconnections(folder.ChildAdded)[1]
        assert(connection and connection.Enabled)

        connection:Disable()
        Instance.new("Folder", folder)
        assert(calls == 0)

        connection:Enable()
        assert(connection.Enabled)
        Instance.new("Folder", folder)
        "#,
    )
    .exec()
    .unwrap();
    let report = tick(&lua, &sched);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(lua.load("return calls").eval::<i64>().unwrap(), 1);
}

#[test]
fn connection_thread_is_the_creator_and_callbacks_inherit_its_context() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "creator", "Changed").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(
        r#"
        task.spawn(function()
            setthreadidentity(6)
            local creator = coroutine.running()
            connection = event:Connect(function() callback_identity = getthreadidentity() end)
            connection_thread_matches = connection.Thread == creator
        end)
    "#,
    )
    .exec()
    .unwrap();
    tick(&lua, &sched);
    assert!(lua
        .globals()
        .get::<bool>("connection_thread_matches")
        .unwrap());

    // Fire from the host's idle context. The scheduled listener should still
    // receive the tracked identity of the coroutine that connected it.
    signals::fire(&lua, &world, "creator", "Changed", MultiValue::new()).unwrap();
    tick(&lua, &sched);
    assert_eq!(lua.globals().get::<i64>("callback_identity").unwrap(), 6);

    signals::connect_native(&lua, &world, "creator", "Changed", "native").unwrap();
    let native_thread: mlua::Value = lua
        .load("local rows=getconnections(event); return rows[1].Thread")
        .eval()
        .unwrap();
    assert_eq!(native_thread, mlua::Value::Nil);
}

#[test]
fn connection_fire_resumes_now_while_defer_and_nested_tasks_stay_queued() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "connection-fire", "Event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(r#"
        immediate = 0
        deferred = 0
        background = false
        connection = event:Connect(function(value)
            immediate = value
            task.wait(0)
            after_yield = true
        end)
        deferred_connection = event:Connect(function() deferred += 1 end)
        task.defer(function() background = true end)
        connection:Fire(17)
        assert(immediate == 17)
        assert(not background)
        assert(after_yield == nil)
        deferred_connection:Defer()
        assert(deferred == 0)
    "#).exec().unwrap();

    assert!(tick(&lua, &sched).errors.is_empty());
    assert_eq!(lua.globals().get::<bool>("after_yield").unwrap(), true);
    assert_eq!(lua.globals().get::<bool>("background").unwrap(), true);
    assert_eq!(lua.globals().get::<i64>("deferred").unwrap(), 1);
}

#[test]
fn connection_fire_inherits_creator_identity_without_running_unrelated_ready_work() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "fire-context", "Event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(r#"
        task.defer(function()
            setthreadidentity(6)
            connection = event:Connect(function() callback_identity = getthreadidentity() end)
        end)
    "#).exec().unwrap();
    assert!(tick(&lua, &sched).errors.is_empty());
    lua.load("task.defer(function() background_ran = true end); connection:Fire(); assert(callback_identity == 6); assert(background_ran == nil)")
        .exec().unwrap();
    assert!(tick(&lua, &sched).errors.is_empty());
    assert_eq!(lua.globals().get::<bool>("background_ran").unwrap(), true);
}


#[test]
fn getconnections_keeps_local_records_when_actor_runtime_is_not_installed() {
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(World::from_snapshot(&json!({
        "version":1,"sequence":0,"nodes":[
            {"id":"game","class_name":"DataModel","name":"game"},
            {"id":"part","class_name":"Part","name":"part","parent":"game"}
        ]
    }), None).unwrap()));
    let sched = Rc::new(RefCell::new(Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    signals::install(&lua, &world).unwrap();
    let event = signals::signal(&lua, &world, "part", "Changed").unwrap();
    lua.globals().set("event", event).unwrap();
    lua.load("event:Connect(function() end); local rows=getconnections(event); assert(#rows==1 and rows[1].Connected and not rows[1].ForeignState)")
        .exec().unwrap();
}

#[test]
fn borrowed_signal_keys_match_hashes_and_empty_lookups_leave_zero_entries() {
    for (world_id, id, name) in [
        (0usize, "", ""),
        (1usize, "game", "Changed"),
        (usize::MAX, "part-99182:child", "property:Position"),
        (0x1234_5678, "local:42", "AncestryChanged"),
    ] {
        assert!(signals::borrowed_key_hashes_match(world_id, id, name));
    }

    let (lua, world, _sched) = fixture();
    let hub = lua
        .app_data_ref::<signals::SignalHubRef>()
        .unwrap()
        .clone();
    assert_eq!(hub.borrow().signal_map_len(), 0);
    assert_eq!(hub.borrow().signal_map_capacity(), 0);

    for i in 0..64 {
        let id = format!("node-{i}");
        assert!(!signals::has_listeners(&lua, &world, &id, "Changed").unwrap());
        assert!(!signals::has_receivers(&lua, &world, &id, "Changed").unwrap());
        assert_eq!(
            signals::owned_status(&lua, &world, &id, "Changed", "owner").unwrap(),
            None
        );
        assert!(
            signals::connection_descriptors(&lua, &world, &id, "Changed")
                .unwrap()
                .is_empty()
        );
        signals::disconnect_owned(&lua, &world, &id, "Changed", "owner").unwrap();
        signals::fire(&lua, &world, &id, "Changed", MultiValue::new()).unwrap();
    }
    assert_eq!(hub.borrow().signal_map_len(), 0);
    assert_eq!(hub.borrow().signal_map_capacity(), 0);
}

#[test]
fn disconnecting_and_firing_remove_empty_signal_entries_and_shrink_map_capacity() {
    let (lua, world, sched) = fixture();
    let hub = lua
        .app_data_ref::<signals::SignalHubRef>()
        .unwrap()
        .clone();

    let mut handles = Vec::new();
    for i in 0..160 {
        let id = format!("ephemeral-{i}");
        let sig = signals::signal(&lua, &world, &id, "Event").unwrap();
        lua.globals().set("sig", sig).unwrap();
        if i % 4 == 0 {
            let conn: Value = lua.load("return sig:Connect(function() end)").eval().unwrap();
            handles.push(conn);
        } else if i % 4 == 1 {
            lua.load("sig:Once(function() end)").exec().unwrap();
        } else if i % 4 == 2 {
            let cb: mlua::Function = lua.load("return function() end").eval().unwrap();
            signals::connect_owned(&lua, &world, &id, "Event", cb, "job-batch", false).unwrap();
        } else {
            signals::connect_native(&lua, &world, &id, "Event", "native-single").unwrap();
        }
    }
    assert_eq!(hub.borrow().signal_map_len(), 160);
    assert!(hub.borrow().signal_map_capacity() >= 160);

    for conn in handles {
        lua.globals().set("conn", conn).unwrap();
        lua.load("conn:Disconnect()").exec().unwrap();
    }
    for i in (1..160).step_by(4) {
        let id = format!("ephemeral-{i}");
        signals::fire(&lua, &world, &id, "Event", MultiValue::new()).unwrap();
    }
    tick(&lua, &sched);
    assert_eq!(signals::cleanup_owner(&lua, "job-batch").unwrap(), 40);
    for i in (3..160).step_by(4) {
        let id = format!("ephemeral-{i}");
        signals::disconnect_owned(&lua, &world, &id, "Event", "native-single").unwrap();
    }

    assert_eq!(hub.borrow().signal_map_len(), 0);
    assert_eq!(hub.borrow().signal_map_capacity(), 0);
}

#[test]
fn closed_instances_prune_purged_nodes_and_cap_growth_without_losing_destroyed_state() {
    let snapshot = json!({
        "version": 1,
        "sequence": 0,
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "server_owned": true},
            {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "server_owned": true}
        ],
        "services": {"Workspace": "ws"}
    });
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let sched = Rc::new(RefCell::new(Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    errors::install(&lua).unwrap();
    signals::install(&lua, &world).unwrap();
    super::world::install(&lua, &world).unwrap();

    let hub = lua
        .app_data_ref::<signals::SignalHubRef>()
        .unwrap()
        .clone();

    // Standalone opaque ID (never in world.nodes) stays tracked after cleanup.
    signals::cleanup_instance(&lua, &world, "opaque-standalone").unwrap();
    assert_eq!(signals::diagnostics(&lua).unwrap().destroyed_instances, 1);

    // Create and destroy 4,500 real local parts; purge the middle 300 from world.nodes.
    lua.load(
        r#"
        parts = {}
        first_changed = nil
        for i = 1, 4500 do
            local p = Instance.new("Part", workspace)
            if i == 1 then
                first_changed = p.Changed
                first_changed:Connect(function() error("destroyed #1 must never fire") end)
            end
            parts[i] = p
        end
        for i = 1, 4500 do
            parts[i]:Destroy()
        end
        "#,
    )
    .exec()
    .unwrap();

    assert!(
        hub.borrow().closed_map_len() <= 4096,
        "closed_instances exceeded cap: {}",
        hub.borrow().closed_map_len()
    );

    // Even #1 (evicted from the 4096-entry FIFO ring) still behaves as destroyed
    // because world.nodes retains its compacted destroyed header!
    lua.load(
        r#"
        firesignal(first_changed, "Name")
        assert(#getconnections(first_changed) == 0)
        "#,
    )
    .exec()
    .unwrap();
    let first_id = super::world::instance_id(&lua.load("return parts[1]").eval().unwrap()).unwrap();
    assert!(signals::connect_native(&lua, &world, &first_id, "Changed", "idle").is_err());

    // Purging world-backed nodes removes their closed_instances entries on sweep.
    let tail_ids: Vec<String> = (4401..=4500)
        .map(|i| {
            super::world::instance_id(&lua.load(format!("return parts[{i}]")).eval().unwrap())
                .unwrap()
        })
        .collect();
    let before = signals::diagnostics(&lua).unwrap().destroyed_instances;
    for id in &tail_ids {
        world.borrow_mut().nodes.remove(id);
    }
    let after = signals::diagnostics(&lua).unwrap().destroyed_instances;
    assert_eq!(after + tail_ids.len(), before);
}

#[test]
fn signal_and_replication_globals_are_executor_closures_and_excluded_from_getrenv() {
    let snapshot = json!({
        "version": 1,
        "sequence": 0,
        "persistent": true,
        "class_parents": {"TextButton": "GuiButton", "GuiButton": "GuiObject"},
        "class_event_signatures": {
            "GuiButton": {"MouseButton1Click": []},
            "TextButton": {"MouseWheelForward": [10, 10], "Corrupt": [999]},
            "Part": {"Touched": [28], "ChildAdded": [28]}
        },
        "services": {"Workspace": "ws"},
        "nodes": [
            {"id": "game", "class_name": "DataModel", "name": "game", "server_owned": true},
            {"id": "ws", "class_name": "Workspace", "name": "Workspace", "parent": "game", "server_owned": true},
            {"id": "btn", "class_name": "TextButton", "name": "Button", "parent": "ws", "server_owned": true, "properties": {}},
            {"id": "plate", "class_name": "Part", "name": "Baseplate", "parent": "ws", "server_owned": true, "properties": {}}
        ]
    });
    let lua = Lua::new();
    let world = Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()));
    let sched = Rc::new(RefCell::new(Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    crate::rust_host::install_bindings(&lua, &world).unwrap();

    lua.load(
        r#"
        for _, name in ipairs({"firesignal", "getconnections", "replicatesignal", "cansignalreplicate"}) do
            local fn = _G[name] or getfenv(0)[name]
            assert(type(fn) == "function", "missing global " .. name)
            assert(isexecutorclosure(fn), name .. " must be marked as executor closure")
            assert(checkclosure(fn), name .. " failed checkclosure")
            assert(isourclosure(fn), name .. " failed isourclosure")
            assert(iscclosure(fn), name .. " must be a C closure")
            assert(not islclosure(fn), name .. " must not be an L closure")
            assert(not pcall(debug.getupvalues, fn), name .. " must reject debug.getupvalues")
        end

        local ok_fire, err_fire = pcall(firesignal, 123)
        assert(not ok_fire and type(err_fire) == "string")
        local ok_conn, err_conn = pcall(getconnections, 123)
        assert(not ok_conn and type(err_conn) == "string")

        -- RBXScriptSignal methods remain ordinary engine closures.
        assert(not isexecutorclosure(workspace.Button.Changed.Connect))
        assert(not isexecutorclosure(workspace.Button.Changed.Once))
        assert(not isexecutorclosure(workspace.Button.Changed.Wait))

        -- None of the executor signal globals may appear in getrenv() or default filtergc("function").
        local renv = getrenv()
        assert(renv.firesignal == nil)
        assert(renv.getconnections == nil)
        assert(renv.replicatesignal == nil)
        assert(renv.cansignalreplicate == nil)

        local non_exec_fns = filtergc("function")
        for _, fn in ipairs(non_exec_fns) do
            assert(fn ~= firesignal and fn ~= getconnections)
            assert(fn ~= replicatesignal and fn ~= cansignalreplicate)
        end

        -- cansignalreplicate behavior across live/inherited/missing/corrupt/local/destroyed/non-signal inputs.
        assert(cansignalreplicate(workspace.Button.MouseWheelForward) == true)
        assert(cansignalreplicate(workspace.Button.MouseButton1Click) == true)
        assert(cansignalreplicate(workspace.Button.MouseEnter) == false)
        assert(cansignalreplicate(workspace.Button.Changed) == false)
        assert(cansignalreplicate(workspace.Button:GetPropertyChangedSignal("Name")) == false)
        assert(cansignalreplicate(workspace.Button.Corrupt) == false)
        -- In the schema but not in the Roblox client's event filter (Myriad
        -- expects false for Baseplate.Touched).
        assert(cansignalreplicate(workspace.Baseplate.Touched) == false)
        assert(cansignalreplicate(workspace.Baseplate.ChildAdded) == false)

        local local_btn = Instance.new("TextButton", workspace)
        assert(cansignalreplicate(local_btn.MouseWheelForward) == false)
        assert(cansignalreplicate(local_btn.MouseButton1Click) == false)

        local cloned_btn = workspace.Button:Clone()
        assert(cansignalreplicate(cloned_btn.MouseWheelForward) == false)

        local conn = workspace.Button.MouseWheelForward:Connect(function() end)
        for _, invalid in ipairs({123, "MouseButton1Click", true, {}, workspace.Button, conn}) do
            local ok = pcall(cansignalreplicate, invalid)
            assert(not ok, "cansignalreplicate must reject non-RBXScriptSignal input")
        end
        assert(not pcall(cansignalreplicate))
        conn:Disconnect()

        local saved_sig = workspace.Button.MouseWheelForward
        workspace.Button:Destroy()
        assert(cansignalreplicate(saved_sig) == false)
        "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn task_spawn_runs_now_and_resumes_threads_like_roblox() {
    let (lua, _world, sched) = fixture();
    let job = lua
        .load(r#"
            order = {}
            task.spawn(function() table.insert(order, "spawn") end)
            task.defer(function() table.insert(order, "defer") end)
            table.insert(order, "after")
            -- GoodSignal: one reusable runner coroutine, resumed with
            -- different handlers by task.spawn.
            local runner
            local function loop()
                while true do
                    local fn, value = coroutine.yield()
                    fn(value)
                end
            end
            runner = coroutine.create(loop)
            coroutine.resume(runner)
            got = {}
            task.spawn(runner, function(v) table.insert(got, v) end, "a")
            task.spawn(runner, function(v) table.insert(got, v) end, "b")
            later = false
            task.delay(0, coroutine.create(function() later = true end))
        "#)
        .into_function()
        .unwrap();
    scheduler::enqueue(&lua, job, mlua::MultiValue::new()).unwrap();
    for _ in 0..3 {
        let report = tick(&lua, &sched);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    let order: String = lua.load("return table.concat(order, ',')").eval().unwrap();
    assert_eq!(order, "spawn,after,defer");
    let got: String = lua.load("return table.concat(got, ',')").eval().unwrap();
    assert_eq!(got, "a,b");
    assert!(lua.globals().get::<bool>("later").unwrap());
}

/// The per-frame report reuses a full pass for a second, then runs a new one.
#[test]
fn periodic_diagnostics_reuse_a_pass_for_a_second() {
    let (lua, world, _sched) = fixture();
    let start = std::time::Instant::now();
    let first = signals::periodic_diagnostics(&lua, start).unwrap();
    assert_eq!(first.destroyed_instances, 0);
    signals::cleanup_instance(&lua, &world, "gone").unwrap();
    let reused = signals::periodic_diagnostics(&lua, start + std::time::Duration::from_millis(500)).unwrap();
    assert_eq!(reused, first);
    let fresh = signals::periodic_diagnostics(&lua, start + std::time::Duration::from_millis(1000)).unwrap();
    assert_eq!(fresh.destroyed_instances, 1);
    assert_eq!(fresh, signals::diagnostics(&lua).unwrap());
}

// Roblox (checked on a server): handlers and :Wait() callers run newest
// connection first; a connection disconnected after the fire but before its
// deferred handler starts (by the firing script or by an earlier handler)
// does not run, a Once included; connections made during delivery wait for
// the next fire.
#[test]
fn handlers_run_newest_first_and_disconnected_ones_are_dropped_before_they_start() {
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "local:order", "event").unwrap();
    lua.globals().set("event", signal).unwrap();
    lua.load(r##"
        log = {}
        task.spawn(function() event:Wait() table.insert(log, "W1") end)
        c2 = event:Connect(function() table.insert(log, "c2") end)
        task.spawn(function() event:Wait() table.insert(log, "W3") end)
        c4 = event:Connect(function()
            table.insert(log, "c4")
            c2:Disconnect()
            event:Connect(function() table.insert(log, "late") end)
        end)
        o5 = event:Once(function() table.insert(log, "o5") end)
        c6 = event:Connect(function() table.insert(log, "c6") end)
    "##).exec().unwrap();
    tick(&lua, &sched);
    signals::fire(&lua, &world, "local:order", "event", MultiValue::new()).unwrap();
    lua.load("c6:Disconnect()").exec().unwrap();
    tick(&lua, &sched);
    assert_eq!(
        lua.load("return table.concat(log, ' ')").eval::<String>().unwrap(),
        "o5 c4 W3 W1"
    );
    lua.load("log = {}; o = event:Once(function() table.insert(log, 'once') end)").exec().unwrap();
    signals::fire(&lua, &world, "local:order", "event", MultiValue::new()).unwrap();
    lua.load("o:Disconnect()").exec().unwrap();
    tick(&lua, &sched);
    assert_eq!(
        lua.load("return table.concat(log, ' ')").eval::<String>().unwrap(),
        "late c4"
    );
}

#[test]
fn signals_take_tens_of_thousands_of_connections_and_waiters_like_roblox() {
    // Roblox (checked on a live server, 2 Dec 2026): 30,000 Connects and 50,000
    // Wait callers on one BindableEvent all run. Rove capped both at 4,096 and
    // re-scanned every record on each Connect/Wait, so large counts were quadratic.
    let (lua, world, sched) = fixture();
    let signal = signals::signal(&lua, &world, "many", "event").unwrap();
    lua.globals().set("event", signal).unwrap();
    let started = Instant::now();
    lua.load(
        "hits=0; resumed=0; for i=1,20000 do event:Connect(function() hits+=1 end) end \
         for i=1,20000 do task.spawn(function() event:Wait(); resumed+=1 end) end",
    )
    .exec()
    .unwrap();
    for _ in 0..4 {
        let report = tick(&lua, &sched);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert_eq!(signals::diagnostics(&lua).unwrap().waiting_coroutines, 20000);
    signals::fire(&lua, &world, "many", "event", MultiValue::new()).unwrap();
    for _ in 0..50 {
        let report = tick(&lua, &sched);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        if lua.globals().get::<i64>("resumed").unwrap() == 20000
            && lua.globals().get::<i64>("hits").unwrap() == 20000
        {
            break;
        }
    }
    assert_eq!(lua.globals().get::<i64>("hits").unwrap(), 20000);
    assert_eq!(lua.globals().get::<i64>("resumed").unwrap(), 20000);
    // Quadratic pruning took minutes here; linear work is well under this.
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
}
