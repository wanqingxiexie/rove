//! Client environment values a LocalScript reads, each checked against a Roblox
//! server (oc-luau) or Roblox's own scripts and documentation.
use super::{
    scheduler::{self, Scheduler},
    world::{World, WorldRef},
};
use mlua::{Lua, MultiValue};
use serde_json::json;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

fn fixture() -> WorldRef {
    let snapshot = json!({"version":1,"sequence":1,"input_capabilities":{"KeyboardEnabled":true,"MouseEnabled":true},
        "services":{"Workspace":"ws","RunService":"run","Stats":"stats","GuiService":"gui","SoundService":"sound",
            "ContextActionService":"cas","UserInputService":"uis","VRService":"vr","Players":"players"},
        "nodes":[
        {"id":"game","class_name":"DataModel","name":"game","parent":null,"properties":{},"server_owned":true},
        {"id":"ws","class_name":"Workspace","name":"Workspace","parent":"game","properties":{},"server_owned":true},
        {"id":"floor","class_name":"Part","name":"Floor","parent":"ws","properties":{"Anchored":true},"server_owned":true},
        {"id":"spawn","class_name":"SpawnLocation","name":"SpawnLocation","parent":"ws","properties":{"Anchored":true},"server_owned":true},
        {"id":"run","class_name":"RunService","name":"RunService","parent":"game","properties":{},"server_owned":true},
        {"id":"stats","class_name":"Stats","name":"Stats","parent":"game","properties":{},"server_owned":true},
        {"id":"gui","class_name":"GuiService","name":"GuiService","parent":"game","properties":{},"server_owned":true},
        {"id":"sound","class_name":"SoundService","name":"SoundService","parent":"game","properties":{},"server_owned":true},
        {"id":"cas","class_name":"ContextActionService","name":"ContextActionService","parent":"game","properties":{},"server_owned":true},
        {"id":"uis","class_name":"UserInputService","name":"UserInputService","parent":"game","properties":{},"server_owned":true},
        {"id":"vr","class_name":"VRService","name":"VRService","parent":"game","properties":{},"server_owned":true},
        {"id":"players","class_name":"Players","name":"Players","parent":"game","properties":{},"server_owned":true},
        {"id":"stored","class_name":"Part","name":"Stored","parent":"game","properties":{},"server_owned":true}
    ]});
    Rc::new(RefCell::new(World::from_snapshot(&snapshot, None).unwrap()))
}

fn setup() -> (Lua, WorldRef, scheduler::SchedulerRef) {
    let lua = Lua::new();
    let ctx = fixture();
    let sched = Rc::new(RefCell::new(Scheduler::new()));
    scheduler::install(&lua, &sched).unwrap();
    super::install_bindings(&lua, &ctx).unwrap();
    (lua, ctx, sched)
}

/// Runs `source` as a scheduled task (so thread identities apply) to completion.
fn run(lua: &Lua, sched: &scheduler::SchedulerRef, source: &str) {
    lua.globals().set("__done", false).unwrap();
    let source = format!("{source}\n__done = true");
    let f = lua.load(&source).into_function().unwrap();
    scheduler::enqueue_with_policy(lua, f, MultiValue::new(), scheduler::TaskPolicy::default()).unwrap();
    for _ in 0..20 {
        let report = scheduler::step(lua, sched, Instant::now(), Duration::from_millis(50));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        if lua.globals().get::<bool>("__done").unwrap() {
            return;
        }
    }
    panic!("task did not finish");
}

#[test]
fn collectgarbage_accepts_only_count_and_answers_whole_kilobytes() {
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local c = collectgarbage("count")
        assert(c == math.floor(c) and c > 0, "whole KB")
        local function msg(...) local ok, e = pcall(collectgarbage, ...) assert(not ok) return tostring(e) end
        local must = "collectgarbage must be called with 'count'; use gcinfo() instead"
        assert(msg("collect") == must and msg("step") == must and msg("COUNT") == must and msg(1) == must)
        assert(msg() == "missing argument #1 to 'collectgarbage' (string expected)", msg())
        assert(msg(nil) == "invalid argument #1 to 'collectgarbage' (string expected, got nil)")
        assert(msg({}) == "invalid argument #1 to 'collectgarbage' (string expected, got table)")
        assert(collectgarbage("count", 5) > 0)
    "#);
}

#[test]
fn game_scripts_lack_plugin_and_internal_test_capabilities() {
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        setthreadidentity(2)
        local run = game:GetService("RunService")
        local function msg(f) local ok, e = pcall(f) assert(not ok) return tostring(e) end
        assert(msg(settings) == "The current thread cannot call 'settings' (lacking capability Plugin)")
        assert(msg(PluginManager) == "The current thread cannot call 'PluginManager' (lacking capability Plugin)")
        assert(msg(function() return run.FrameNumber end) == "The current thread cannot read 'FrameNumber' (lacking capability InternalTest)")
        assert(msg(function() return run.frameNumber end) == "The current thread cannot read 'FrameNumber' (lacking capability InternalTest)")
        assert(msg(function() run.FrameNumber = 5 end) == "The current thread cannot write 'FrameNumber' (lacking capability InternalTest)")
        local stats = game:GetService("Stats")
        assert(msg(function() return stats:GetMemoryCategoryNames() end) == "The current thread cannot call 'GetMemoryCategoryNames' (lacking capability InternalTest)")
        assert(msg(function() return Instance.new("VideoFrame").MaximumResolution end) == "The current thread cannot read 'MaximumResolution' (lacking capability InternalTest)")
        setthreadidentity(8)
        assert(settings().ClassName == "GlobalSettings")
    "#);
}

#[test]
fn bind_to_render_step_casts_arguments_like_reflection() {
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local run = game:GetService("RunService")
        local f = function() end
        local function msg(...) local ok, e = pcall(run.BindToRenderStep, run, ...) assert(not ok) return tostring(e) end
        assert(msg() == "Argument 1 missing or nil")
        assert(msg("a") == "Argument 2 missing or nil")
        assert(msg("a", 1) == "Argument 3 missing or nil")
        assert(msg("a", 1, 5) == "Unable to cast double to Function")
        assert(msg("a", "x", f) == "Unable to cast string to int")
        assert(msg("a", {}, f) == "Unable to cast Array to int")
        assert(msg("a", Enum.RenderPriority.Camera, f) == "Unable to cast RenderPriority to int")
        assert(msg(nil, 1, f) == "Argument 1 missing or nil")
        for _, p in { -5, 1.7, 1e10, "5", true, 2001 } do
            assert(pcall(run.BindToRenderStep, run, "p", p, f))
        end
        assert(pcall(run.BindToRenderStep, run, 1, 1, f))
        assert(pcall(run.BindToRenderStep, run, "", 1, f))
        assert(pcall(run.BindToRenderStep, run, string.rep("a", 300), 1, f))
        local ok, e = pcall(run.UnbindFromRenderStep, run)
        assert(not ok and tostring(e) == "Argument 1 missing or nil")
        assert(pcall(run.UnbindFromRenderStep, run, 1))
        assert(pcall(run.UnbindFromRenderStep, run, "nope"))
    "#);
}

#[test]
fn stats_count_instances_and_workspace_parts_and_cast_memory_tags() {
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local stats = game:GetService("Stats")
        assert(stats.InstanceCount >= 13, stats.InstanceCount)
        local before = stats.InstanceCount
        local extra = Instance.new("Folder")
        assert(stats.InstanceCount == before + 1)
        -- Floor and SpawnLocation; the Part outside the Workspace is not simulated.
        assert(stats.PrimitivesCount == 2, stats.PrimitivesCount)
        Instance.new("Part").Parent = workspace
        assert(stats.PrimitivesCount == 3)
        local function msg(v) local ok, e = pcall(stats.GetMemoryUsageMbForTag, stats, v) assert(not ok) return tostring(e) end
        assert(msg(nil) == "Argument 1 missing or nil")
        assert(msg(true) == "Unable to cast bool to DeveloperMemoryTag")
        assert(msg({}) == "Unable to cast Array to DeveloperMemoryTag")
        assert(msg(Enum.KeyCode.A) == "Unable to cast KeyCode to DeveloperMemoryTag")
        assert(msg(999) == "Unable to cast double to DeveloperMemoryTag")
        assert(msg("gui") == "Unable to cast string to DeveloperMemoryTag")
        for _, v in { Enum.DeveloperMemoryTag.Gui, "Gui", 2.5, 5 } do
            assert(type(stats:GetMemoryUsageMbForTag(v)) == "number")
        end
    "#);
}

#[test]
fn client_settings_and_menus_answer_like_a_desktop_client() {
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local gs = UserSettings():GetService("UserGameSettings")
        -- CameraInput multiplies vertical rotation by this; 0 froze it.
        assert(gs:GetCameraYInvertValue() == 1 and gs:GetCameraYInvertValue(1) == 1)
        assert(gs:GetOnboardingCompleted("DynamicThumbstick") == false)
        local ok, e = pcall(gs.GetOnboardingCompleted, gs)
        assert(not ok and tostring(e) == "Argument 1 missing or nil")
        local camera = workspace.CurrentCamera
        assert(camera:GetPanSpeed() == 0 and camera:GetTiltSpeed() == 0)
        local gui = game:GetService("GuiService")
        assert(gui:GetEmotesMenuOpen() == false and gui:GetInspectMenuEnabled() == true)
        gui:SetInspectMenuEnabled(false)
        assert(gui:GetInspectMenuEnabled() == false)
        local kind, object = game:GetService("SoundService"):GetListener()
        assert(kind == Enum.ListenerType.Camera and object == nil)
        assert(game:GetService("ContextActionService"):GetCurrentLocalToolIcon() == "")
        assert(game:GetService("UserInputService"):IsGamepadButtonDown(Enum.UserInputType.Gamepad1, Enum.KeyCode.ButtonA) == false)
        local vr = game:GetService("VRService")
        assert(vr.GuiInputUserCFrame == Enum.UserCFrame.Head and vr.ThirdPersonFollowCamEnabled == true)
    "#);
}

/// Roblox (checked on a server): a camera outside the Workspace stays current; after
/// `CurrentCamera = nil` or destroying it, CurrentCamera reads nil / the dead camera
/// until the engine assigns a new Workspace camera a frame later.
#[test]
fn current_camera_is_replaced_a_frame_after_nil_or_destroy() {
    let (lua, ctx, sched) = setup();
    run(&lua, &sched, r#"
        local first = workspace.CurrentCamera
        assert(first and first.Parent == workspace)
        local loose = Instance.new("Camera")
        workspace.CurrentCamera = loose
        assert(workspace.CurrentCamera == loose and loose.Parent == nil)
        workspace.CurrentCamera = nil
        assert(workspace.CurrentCamera == nil)
    "#);
    super::camera::ensure_current_camera(&lua, &ctx).unwrap();
    run(&lua, &sched, r#"
        local second = workspace.CurrentCamera
        assert(second ~= nil and second:IsA("Camera") and second.Parent == workspace)
        assert(second.CameraType == Enum.CameraType.Custom)
        second:Destroy()
        assert(workspace.CurrentCamera == second)
        __destroyed = second
    "#);
    super::camera::ensure_current_camera(&lua, &ctx).unwrap();
    run(&lua, &sched, r#"
        local third = workspace.CurrentCamera
        assert(third ~= nil and third ~= __destroyed and third.Parent == workspace)
        local loose = Instance.new("Camera")
        workspace.CurrentCamera = loose
    "#);
    super::camera::ensure_current_camera(&lua, &ctx).unwrap();
    run(&lua, &sched, r#"assert(workspace.CurrentCamera.Parent == nil)"#);
}

#[test]
fn stats_frame_times_are_measured_each_frame() {
    let (lua, ctx, sched) = setup();
    for elapsed in [0.02, 0.015] {
        let report = super::frame_phases::step(&lua, &ctx, &sched, Instant::now(), elapsed, Duration::from_millis(20)).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    run(&lua, &sched, r#"
        local stats = game:GetService("Stats")
        assert(stats.FrameTime == 0.015, stats.FrameTime)
        assert(stats.HeartbeatTime > 0 and stats.HeartbeatTime < 1)
        assert(math.abs(stats.HeartbeatTimeMs - stats.HeartbeatTime * 1000) < 1e-9)
        assert(stats.PhysicsStepTime >= 0 and stats.PhysicsStepTimeMs >= 0)
        assert(stats.HeartbeatTimeMs ~= 16.6)
    "#);
}

#[test]
fn audio_attenuation_curves_follow_roblox() {
    // Each line was checked on a real server with oc-luau (Brookhaven calls
    // AudioEmitter:SetDistanceAttenuation).
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local function dump(t)
            local keys = {}
            for k, v in pairs(t) do table.insert(keys, string.format("%.9g=%.9g", k, v)) end
            table.sort(keys)
            return table.concat(keys, ",")
        end
        local e = Instance.new("AudioEmitter")
        assert(next(e:GetDistanceAttenuation()) == nil)
        e:SetDistanceAttenuation({[0]=1, [10]=0.5, [100]=0})
        assert(dump(e:GetDistanceAttenuation()) == "0=1,100=0,10=0.5", dump(e:GetDistanceAttenuation()))
        assert(e:GetDistanceAttenuation() ~= e:GetDistanceAttenuation())
        e:SetDistanceAttenuation({[-5]=2, ["7"]="0.25"})
        assert(dump(e:GetDistanceAttenuation()) == "0=1,7=0.25", dump(e:GetDistanceAttenuation()))
        e:SetDistanceAttenuation({[5]=0/0, [1e39]=-1})
        assert(dump(e:GetDistanceAttenuation()) == "3.40282347e+38=0,5=0", dump(e:GetDistanceAttenuation()))
        e:SetDistanceAttenuation({[7]=0.7})
        local ok, msg = pcall(function() e:SetDistanceAttenuation({a=1}) end)
        assert(not ok and msg == "AudioEmitter:SetDistanceAttenuation: numeric key expected.", msg)
        ok, msg = pcall(function() e:SetDistanceAttenuation({[1]=true}) end)
        assert(not ok and msg == "AudioEmitter:SetDistanceAttenuation: numeric value expected.", msg)
        assert(dump(e:GetDistanceAttenuation()) == "7=0.699999988")
        local many = {} for i = 1, 401 do many[i] = 0.5 end
        ok, msg = pcall(function() e:SetDistanceAttenuation(many) end)
        assert(not ok and msg == "AudioEmitter:SetDistanceAttenuation called with too many points", msg)
        many[401] = nil
        e:SetDistanceAttenuation(many)
        local n = 0 for _ in pairs(e:GetDistanceAttenuation()) do n += 1 end
        assert(n == 400)
        e:SetDistanceAttenuation(nil)
        assert(next(e:GetDistanceAttenuation()) == nil)
        e:SetAngleAttenuation({[-10]=1, [90]=0.5, [200]=0.25})
        assert(dump(e:GetAngleAttenuation()) == "0=1,180=0.25,90=0.5", dump(e:GetAngleAttenuation()))
        local l = Instance.new("AudioListener")
        ok, msg = pcall(function() l:SetDistanceAttenuation({a=1}) end)
        assert(msg == "AudioListener:SetDistanceAttenuation: numeric key expected.", msg)
        l:SetDistanceAttenuation({[3]=0.5})
        assert(dump(l:GetDistanceAttenuation()) == "3=0.5")
    "#);
}

#[test]
fn get_core_answers_the_friending_events_core_scripts_register() {
    // CoreScripts' FriendingUtility registers PlayerFriendedEvent and
    // PlayerUnfriendedEvent (BindableEvents) on every client; Brookhaven reads one.
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local sg = game:GetService("StarterGui")
        local friended = sg:GetCore("PlayerFriendedEvent")
        assert(typeof(friended) == "Instance" and friended.ClassName == "BindableEvent")
        assert(sg:GetCore("PlayerFriendedEvent") == friended)
        local unfriended = sg:GetCore("PlayerUnfriendedEvent")
        assert(unfriended.ClassName == "BindableEvent" and unfriended ~= friended)
        assert(typeof(friended.Event) == "RBXScriptSignal")
        assert(type(sg:GetCore("GetBlockedUserIds")) == "table")
        local ok, msg = pcall(function() return sg:GetCore("NotACoreThing") end)
        assert(not ok and msg:find("has not been registered by the CoreScripts", 1, true))
    "#);
}

#[test]
fn children_named_like_undeclared_signals_are_found_and_require_rejects_non_instances() {
    // Pet Simulator 99 keeps a ModuleScript named "RenderStepped" and requires
    // folder.RenderStepped: on Roblox a class without that event finds the child.
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local folder = Instance.new("Folder")
        local m = Instance.new("ModuleScript")
        m.Name = "RenderStepped"
        m.Parent = folder
        local h = Instance.new("Folder")
        h.Name = "Heartbeat"
        h.Parent = folder
        assert(folder.RenderStepped == m, tostring(folder.RenderStepped))
        assert(folder.Heartbeat == h)
        local changed = Instance.new("Folder")
        changed.Name = "Changed"
        changed.Parent = folder
        assert(typeof(folder.Changed) == "RBXScriptSignal")
        local part = Instance.new("Part")
        local t = Instance.new("Folder")
        t.Name = "Touched"
        t.Parent = part
        assert(typeof(part.Touched) == "RBXScriptSignal")
        assert(typeof(game:GetService("RunService").RenderStepped) == "RBXScriptSignal")
        local invalid = "Attempted to call require with invalid argument(s)."
        for _, v in ipairs({game:GetService("RunService").RenderStepped, print, buffer.create(1), Enum.KeyCode.A, newproxy()}) do
            local ok, msg = pcall(require, v)
            assert(not ok and msg == invalid, tostring(msg))
        end
    "#);
}

#[test]
fn queued_resumes_of_finished_threads_do_nothing() {
    // Roblox (checked with oc-luau): a deferred or delayed thread that finished or was
    // closed before the scheduler got to it is skipped without an error; Rove used to
    // report "coroutine is non-resumable" (Steal An Egg).
    let (lua, _ctx, sched) = setup();
    lua.load(r#"
        local a = coroutine.create(function() coroutine.yield() end)
        coroutine.resume(a)
        task.defer(a)
        coroutine.resume(a)
        local b = coroutine.create(function() coroutine.yield() end)
        coroutine.resume(b)
        task.delay(0, b)
        coroutine.close(b)
        __statuses = coroutine.status(a) .. "," .. coroutine.status(b)
    "#).exec().unwrap();
    for _ in 0..5 {
        let report = scheduler::step(&lua, &sched, Instant::now(), Duration::from_millis(50));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert_eq!(lua.globals().get::<String>("__statuses").unwrap(), "dead,dead");
}

#[test]
fn wait_for_child_timeouts_follow_roblox() {
    // Roblox (checked on a server): 0, negatives and NaN fail even when the child exists;
    // math.huge and a non-number timeOut wait without a limit. Pet Simulator 99 passes
    // math.huge.
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local f = Instance.new("Folder")
        local y = Instance.new("Folder")
        y.Name = "Y"
        y.Parent = f
        for _, v in ipairs({0, -1, 0/0, -math.huge}) do
            local ok, msg = pcall(function() return f:WaitForChild("Y", v) end)
            assert(not ok and tostring(msg):find("illegal argument #2 (timeOut must be greater than 0)", 1, true), tostring(msg))
        end
        assert(f:WaitForChild("Y", math.huge) == y)
        assert(f:WaitForChild("Y", "0.1") == y)
        assert(f:WaitForChild("Y", 1e300) == y)
    "#);
}

#[test]
fn enum_legacy_names_answer_the_current_item() {
    // Roblox (checked on a server): Enum.Font.GothamSemibold is Enum.Font.GothamMedium
    // (value 18), from the API dump's LegacyNames; Pet Simulator 99 uses it.
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        assert(Enum.Font.GothamSemibold == Enum.Font.GothamMedium)
        assert(Enum.Font.GothamSemibold.Value == 18)
        assert(Enum.RaycastFilterType.Blacklist == Enum.RaycastFilterType.Exclude)
        assert(Enum.KeyCode.Unknown == Enum.KeyCode.None)
    "#);
}

#[test]
fn gamepad_cursor_methods_answer_like_a_client_without_a_gamepad() {
    // Roblox (checked on a server): both succeed and the cursor stays off; a value that
    // is no Instance fails the cast. Pet Simulator 99's TabController calls them.
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local g = game:GetService("GamepadService")
        g:DisableGamepadCursor()
        g:EnableGamepadCursor(nil)
        g:EnableGamepadCursor(Instance.new("Frame"))
        local ok, msg = pcall(function() g:EnableGamepadCursor("x") end)
        assert(not ok and msg == "Unable to cast value to Object", tostring(msg))
    "#);
}

#[test]
fn enum_types_have_no_name_member() {
    // Roblox (checked on a server): Enum.SortOrder.Name is the EnumItem named Name.
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        assert(typeof(Enum.SortOrder.Name) == "EnumItem" and Enum.SortOrder.Name.Value == 0)
        local ok, msg = pcall(function() return Enum.KeyCode.Name end)
        assert(not ok and msg == 'Name is not a valid member of "Enum.KeyCode"', tostring(msg))
    "#);
}

#[test]
fn debug_getupvalues_and_setupvalue_accept_live_stack_levels_and_reject_c_frames() {
    let (lua, _ctx, sched) = setup();
    run(&lua, &sched, r#"
        local function make(outer_secret, outer_count)
            local function target()
                local function run_inner(inner_tag)
                    if false then inner_tag = "" end
                    local function nested()
                        local before = debug.getupvalues(3)
                        assert(before[1] == "initial" and before[2] == 10, "level 3 getupvalues mismatch")
                        assert(getupvalues(3)[1] == "initial")
                        assert(debug.setupvalue(3, 1, "updated") == true)
                        assert(setupvalue(3, 2, 42) == true)
                        -- Level 1 is nested itself, which captures inner_tag from run_inner.
                        assert(debug.getupvalues(1)[1] == "inner")
                        assert(debug.setupvalue(1, 1, "changed") == true)
                        assert(inner_tag == "changed")
                    end
                    nested()
                    assert(inner_tag == "changed")
                end
                run_inner("inner")
                return outer_secret, outer_count
            end
            return target()
        end
        local got_secret, got_count = make("initial", 10)
        assert(got_secret == "updated" and got_count == 42)

        -- C frames (level 0 is debug.*, level 1 inside pcall is pcall) and C closures must be rejected.
        assert(not pcall(debug.getupvalues, 0))
        assert(not pcall(debug.setupvalue, 0, 1, 1))
        assert(not pcall(debug.getupvalues, 1))
        assert(not pcall(debug.setupvalue, 1, 1, 1))
        assert(not pcall(debug.getupvalues, print))
        assert(not pcall(debug.setupvalue, print, 1, 1))

        -- Out-of-range, negative, fractional, and non-integer levels and invalid upvalue slots error cleanly.
        assert(not pcall(function() return debug.getupvalues(-1) end))
        assert(not pcall(function() return debug.getupvalues(9999) end))
        assert(not pcall(function() return debug.getupvalues(1.5) end))
        assert(not pcall(function() return debug.getupvalues("bad") end))
        assert(not pcall(function() return debug.setupvalue(-1, 1, 1) end))
        assert(not pcall(function() return debug.setupvalue(9999, 1, 1) end))
        assert(not pcall(function() return debug.setupvalue(1.5, 1, 1) end))
        assert(not pcall(function() return debug.setupvalue("bad", 1, 1) end))
        local function make_one(captured)
            local function with_one()
                -- Inside pcall(fn): level 1 = fn, level 2 = pcall (C), level 3 = with_one.
                local ok_get, upvals = pcall(function() return debug.getupvalues(3) end)
                assert(ok_get and upvals[1] == 5)
                local ok_zero, err_zero = pcall(function() return debug.setupvalue(3, 0, 1) end)
                assert(not ok_zero and tostring(err_zero):find("start at 1", 1, true))
                local ok_oob, err_oob = pcall(function() return debug.setupvalue(3, 99, 1) end)
                assert(not ok_oob and tostring(err_oob):find("out of range", 1, true))
                return captured
            end
            return with_one()
        end
        assert(make_one(5) == 5)
    "#);
}
