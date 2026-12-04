use rove_runtime_sys::mlua::{Function, Lua, Result, Table};

unsafe extern "C-unwind" {
    fn rove_vm_closures_install(state: *mut rove_runtime_sys::ffi::lua_State);
    fn rove_vm_closures_mark(state: *mut rove_runtime_sys::ffi::lua_State, index: std::ffi::c_int);
    fn rove_vm_getstack(state: *mut rove_runtime_sys::ffi::lua_State) -> std::ffi::c_int;
    fn rove_vm_setstack(state: *mut rove_runtime_sys::ffi::lua_State) -> std::ffi::c_int;
}

fn setup_lua() -> Result<Lua> {
    let lua = Lua::new();
    unsafe {
        lua.exec_raw::<()>((), |state| {
            rove_vm_closures_install(state);
        })?;
    }
    let getstack = unsafe {
        lua.exec_raw::<Function>((), |state| {
            rove_runtime_sys::ffi::lua_pushcfunction(state, rove_vm_getstack);
        })?
    };
    let setstack = unsafe {
        lua.exec_raw::<Function>((), |state| {
            rove_runtime_sys::ffi::lua_pushcfunction(state, rove_vm_setstack);
        })?
    };
    let debug: Table = lua.globals().get("debug")?;
    debug.set("getstack", getstack)?;
    debug.set("setstack", setstack)?;
    Ok(lua)
}

#[test]
fn coroutine_getstack_and_setstack_read_and_mutate_suspended_locals() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            local function inner(x, y)
                local z = x .. ":" .. y
                local resumed = coroutine.yield(z)
                return x, y, z, resumed
            end

            local function outer(prefix)
                local a, b, c, d = inner(prefix, "init")
                return prefix, a, b, c, d
            end

            local co = coroutine.create(outer)
            local rok, yielded = coroutine.resume(co, "hello")
            assert(rok and yielded == "hello:init")

            -- Level 1 is inner, level 2 is outer.
            local inner_slots = debug.getstack(co, 1)
            assert(type(inner_slots) == "table")
            assert(inner_slots[1] == "hello" and inner_slots[2] == "init" and inner_slots[3] == "hello:init")
            assert(debug.getstack(co, 1, 1) == "hello")
            assert(debug.getstack(co, 1, 2) == "init")
            assert(debug.getstack(co, 1, 3) == "hello:init")

            local outer_slots = debug.getstack(co, 2)
            assert(outer_slots[1] == "hello")
            assert(debug.getstack(co, 2, 1) == "hello")

            -- Mutate locals on both suspended frames and verify after resume.
            debug.setstack(co, 1, 1, "mutated_x")
            debug.setstack(co, 1, 3, "mutated_z")
            debug.setstack(co, 2, 1, "mutated_prefix")

            local ok_bad_idx = pcall(debug.getstack, co, 1, 100000)
            assert(not ok_bad_idx)
            local ok_bad_set = pcall(debug.setstack, co, 1, 100000, 1)
            assert(not ok_bad_set)

            local ok2, p, a, b, c, d = coroutine.resume(co, "done")
            assert(ok2)
            assert(p == "mutated_prefix", tostring(p))
            assert(a == "mutated_x", tostring(a))
            assert(b == "init", tostring(b))
            assert(c == "mutated_z", tostring(c))
            assert(d == "done", tostring(d))
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn running_thread_overload_matches_same_thread_getstack_and_setstack() -> Result<()> {
    let lua = setup_lua()?;
    let main_thread = unsafe {
        lua.exec_raw::<rove_runtime_sys::mlua::Thread>((), |state| {
            rove_runtime_sys::ffi::lua_pushthread(state);
        })?
    };
    lua.globals().set("main_thread", main_thread)?;

    let ok: bool = lua
        .load(
            r#"
            local function probe(a, b, thread_ref)
                local me = thread_ref or coroutine.running()
                assert(type(me) == "thread")
                local direct_tbl = debug.getstack(1)
                local thread_tbl = debug.getstack(me, 1)
                assert(direct_tbl[1] == a and thread_tbl[1] == a)
                assert(direct_tbl[2] == b and thread_tbl[2] == b)
                assert(debug.getstack(1, 1) == a and debug.getstack(me, 1, 1) == a)
                assert(debug.getstack(1, 2) == b and debug.getstack(me, 1, 2) == b)

                debug.setstack(me, 1, 2, "patched")
                assert(b == "patched")
                assert(debug.getstack(1, 2) == "patched")
                return a, b
            end

            -- Main thread (passing main_thread explicitly since coroutine.running() is nil on main).
            local m1, m2 = probe(42, "orig", main_thread)
            assert(m1 == 42 and m2 == "patched")

            -- Inside a running coroutine where coroutine.running() returns the active thread.
            local co = coroutine.create(function()
                return probe(99, "co_orig")
            end)
            local rok, c1, c2 = coroutine.resume(co)
            assert(rok and c1 == 99 and c2 == "patched")
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn hook_forwarder_frames_are_skipped_on_same_thread_and_coroutine() -> Result<()> {
    let lua = setup_lua()?;
    let make_exec_hook: Function = lua
        .load(
            r#"
            return function()
                local function sync_hook(arg)
                    -- Level 1 = sync_hook, level 2 = caller (skipping PEF_HOOK_FORWARD).
                    local caller_slots = debug.getstack(2)
                    assert(caller_slots[1] == "caller_secret")
                    assert(debug.getstack(2, 1) == "caller_secret")
                    debug.setstack(2, 1, "caller_mutated")
                    return "hooked:" .. tostring(arg)
                end
                local function yield_hook(arg)
                    local resumed = coroutine.yield("hook_yield:" .. tostring(arg))
                    return "hook_done:" .. tostring(resumed)
                end
                return sync_hook, yield_hook
            end
        "#,
        )
        .set_name("@exec_hook")
        .eval()?;
    unsafe {
        lua.exec_raw::<()>((make_exec_hook.clone(),), |state| {
            rove_vm_closures_mark(state, -1);
        })?;
    }
    lua.globals().set("make_exec_hook", make_exec_hook)?;

    let ok: bool = lua
        .load(
            r#"
            local sync_hook, yield_hook = make_exec_hook()

            -- 1) Same-thread PEF_HOOK_FORWARD skipping
            local function game_target(v)
                return v
            end
            hookfunction(game_target, sync_hook)

            local function sync_caller(secret)
                local res = game_target("arg1")
                return res, secret
            end
            local res, mutated = sync_caller("caller_secret")
            assert(res == "hooked:arg1" and mutated == "caller_mutated")

            -- 2) Suspended coroutine with hook closure yielding (hook -> forwarder -> caller)
            local function susp_target(v)
                return v
            end
            hookfunction(susp_target, yield_hook)

            local function susp_caller(tag)
                local out = susp_target(tag .. "_in")
                return tag, out
            end
            local co = coroutine.create(susp_caller)
            local rok1, yv = coroutine.resume(co, "co_tag")
            assert(rok1 and yv == "hook_yield:co_tag_in")

            -- Level 1 = yield_hook, level 2 = susp_caller (forwarder skipped).
            assert(debug.getstack(co, 1, 1) == "co_tag_in")
            local caller_tbl = debug.getstack(co, 2)
            assert(caller_tbl[1] == "co_tag")
            assert(debug.getstack(co, 2, 1) == "co_tag")
            debug.setstack(co, 2, 1, "co_tag_patched")

            local rok2, rtag, rout = coroutine.resume(co, "ok")
            assert(rok2 and rtag == "co_tag_patched" and rout == "hook_done:ok")

            -- 3) Suspended coroutine yielded directly via coroutine.yield hook (forwarder at ci - 1)
            local function direct_yield_target(v)
                return v
            end
            hookfunction(direct_yield_target, coroutine.yield)
            local function direct_caller(secret)
                local res2 = direct_yield_target("pause")
                return secret, res2
            end
            local co2 = coroutine.create(direct_caller)
            local d1, dv = coroutine.resume(co2, "direct_secret")
            assert(d1 and dv == "pause")
            -- Level 1 skips PEF_HOOK_FORWARD and lands directly on direct_caller.
            assert(debug.getstack(co2, 1, 1) == "direct_secret")
            debug.setstack(co2, 1, 1, "direct_patched")
            local d2, ds, dr = coroutine.resume(co2, "resumed")
            assert(d2 and ds == "direct_patched" and dr == "resumed")
            return true
        "#,
        )
        .set_name("@game_chunk")
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn level_zero_and_unstarted_dead_coroutine_errors_match_spec() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            local function assert_err(expected, fn, ...)
                local ok, err = pcall(fn, ...)
                assert(not ok, "expected error containing '" .. expected .. "'")
                assert(string.find(tostring(err), expected, 1, true),
                    "unexpected error: " .. tostring(err))
            end

            -- Level 0 on running thread (C frame for getstack/setstack).
            assert_err("interpreted Luau frame required", debug.getstack, 0)
            assert_err("interpreted Luau frame required", debug.getstack, 0, 1)
            assert_err("interpreted Luau frame required", debug.setstack, 0, 1, 1)

            -- Negative level still reports debug index or level out of range.
            assert_err("debug index or level out of range", debug.getstack, -1)
            assert_err("debug index or level out of range", debug.setstack, -1, 1, 1)

            -- Unstarted coroutine: ci == base_ci, so level 0 and 1 are out of range.
            local unstarted = coroutine.create(function(x)
                coroutine.yield(x)
                return x
            end)
            assert_err("stack level out of range", debug.getstack, unstarted, 0)
            assert_err("stack level out of range", debug.getstack, unstarted, 1)
            assert_err("stack level out of range", debug.setstack, unstarted, 0, 1, 1)
            assert_err("stack level out of range", debug.setstack, unstarted, 1, 1, 1)

            -- Suspended at coroutine.yield: level 0 is the C frame (coroutine.yield).
            local rok1 = coroutine.resume(unstarted, 123)
            assert(rok1 and coroutine.status(unstarted) == "suspended")
            assert_err("interpreted Luau frame required", debug.getstack, unstarted, 0)
            assert_err("interpreted Luau frame required", debug.getstack, unstarted, 0, 1)
            assert_err("interpreted Luau frame required", debug.setstack, unstarted, 0, 1, 1)
            assert(debug.getstack(unstarted, 1, 1) == 123)

            -- Dead/finished coroutine: ci == base_ci again.
            local rok2, ret = coroutine.resume(unstarted)
            assert(rok2 and ret == 123 and coroutine.status(unstarted) == "dead")
            assert_err("stack level out of range", debug.getstack, unstarted, 0)
            assert_err("stack level out of range", debug.getstack, unstarted, 1)
            assert_err("stack level out of range", debug.setstack, unstarted, 0, 1, 1)
            assert_err("stack level out of range", debug.setstack, unstarted, 1, 1, 1)

            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn setstack_rejects_omitted_value_and_accepts_explicit_nil() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            local function same_thread_omitted()
                local x = 10
                -- Level 1 inside pcall is pcall itself (C frame); level 2 is same_thread_omitted.
                return pcall(debug.setstack, 2, 1)
            end
            local ok1, err1 = same_thread_omitted()
            assert(not ok1 and string.find(tostring(err1), "missing argument", 1, true), tostring(err1))

            local function co_body(x)
                coroutine.yield()
                return x
            end
            local co = coroutine.create(co_body)
            assert(coroutine.resume(co, "keep"))
            local ok2, err2 = pcall(debug.setstack, co, 1, 1)
            assert(not ok2 and string.find(tostring(err2), "missing argument", 1, true), tostring(err2))

            -- Explicit nil is valid and clears the slot.
            debug.setstack(co, 1, 1, nil)
            assert(debug.getstack(co, 1, 1) == nil)
            local ok3, val = coroutine.resume(co)
            assert(ok3 and val == nil)

            local function same_thread_nil(a)
                debug.setstack(1, 1, nil)
                return a
            end
            assert(same_thread_nil("gone") == nil)
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn setstack_cross_thread_gc_barrier_keeps_fresh_table_alive() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            local function target_worker(slot)
                coroutine.yield("ready")
                return slot
            end

            for round = 1, 16 do
                local co = coroutine.create(target_worker)
                local ok1, msg = coroutine.resume(co, "initial")
                assert(ok1 and msg == "ready")

                -- Advance incremental GC while co is suspended so co can be marked black
                -- before debug.setstack writes a white freshly-allocated table into it.
                collectgarbage("restart")
                for _ = 1, round do
                    local churn = { {}, {}, tostring(round) }
                    collectgarbage("step", 1)
                end

                do
                    local fresh_table = { marker = "alive_" .. round, nested = { round * 10 } }
                    debug.setstack(co, 1, 1, fresh_table)
                    fresh_table = nil
                end

                -- Drop all external references and force multiple full collections.
                for _ = 1, 64 do
                    local garbage = { round, string.rep("g", 64) }
                end
                collectgarbage("collect")
                collectgarbage("collect")

                local ok2, survived = coroutine.resume(co)
                assert(ok2, "resume failed on round " .. round)
                assert(type(survived) == "table", "table collected on round " .. round)
                assert(survived.marker == "alive_" .. round)
                assert(type(survived.nested) == "table" and survived.nested[1] == round * 10)
            end
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn setstack_cannot_overwrite_active_child_func_on_coroutine_or_same_thread() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            -- 1. Suspended coroutine: slot at coroutine.yield (child->func) and above
            -- must not be exposed or writable, and resuming co after rejected writes works.
            local co = coroutine.create(function(x)
                local tmp = (function(a, b, c, d) return a + b + c + d end)(1, 2, 3, 4)
                coroutine.yield(tmp)
                return x, tmp
            end)
            local ok1, yielded = coroutine.resume(co, 42)
            assert(ok1 and yielded == 10)
            local regs = debug.getstack(co, 1)
            -- Only live registers strictly below coroutine.yield are visible (x and tmp).
            assert(regs[1] == 42 and regs[2] == 10)
            assert(regs[3] == nil)
            local ok_yield_slot, err_yield = pcall(debug.setstack, co, 1, 3, 12345)
            assert(not ok_yield_slot and tostring(err_yield):find("stack index out of range", 1, true))
            local ok_high_slot, err_high = pcall(debug.setstack, co, 1, 6, { dead = true })
            assert(not ok_high_slot and tostring(err_high):find("stack index out of range", 1, true))

            -- Mutating live local slot 1 works and resuming co succeeds safely.
            debug.setstack(co, 1, 1, 99)
            local ok2, x_out, tmp_out = coroutine.resume(co)
            assert(ok2 and x_out == 99 and tmp_out == 10)

            -- 2. Same-thread level 2: verify overwriting the active child CallInfo::func
            -- slot holding `inner` is rejected (note pcall adds 1 frame, so level 3 = outer).
            local function inner()
                local parent_regs = debug.getstack(2)
                local blocked = 0
                for i, v in pairs(parent_regs) do
                    if v == inner then
                        local ok_w, err_w = pcall(debug.setstack, 3, i, 12345)
                        if not ok_w then
                            assert(tostring(err_w):find("cannot overwrite active call frame function", 1, true), tostring(err_w))
                            blocked += 1
                        end
                    end
                end
                assert(blocked == 1, "expected exactly 1 active CallInfo::func slot to be protected, got " .. tostring(blocked))
                return true
            end
            local function outer(a)
                return inner(), a
            end
            local r1, r2 = outer("safe")
            assert(r1 == true and r2 == "safe")

            -- 3. Zero-local yielding coroutine (`register_count == 0`) returns {} and rejects slot 1;
            -- explicit nil 3rd argument on coroutine overload returns the full slot table.
            local empty_co = coroutine.create(function()
                coroutine.yield("zero")
                return "done"
            end)
            local ok_z1, z_msg = coroutine.resume(empty_co)
            assert(ok_z1 and z_msg == "zero")
            local z_regs = debug.getstack(empty_co, 1, nil)
            assert(type(z_regs) == "table" and next(z_regs) == nil)
            local ok_z_slot, err_z_slot = pcall(debug.getstack, empty_co, 1, 1)
            assert(not ok_z_slot and tostring(err_z_slot):find("stack index out of range", 1, true))
            local ok_z2, z_res = coroutine.resume(empty_co)
            assert(ok_z2 and z_res == "done")

            -- 4. Deeper frame on same thread (level >= 2) also rejects writing into active child
            -- slots above `(frame + 1)->func` (not just `child->func`).
            local function deep_child(child_arg)
                local parent_regs = debug.getstack(2)
                local func_slot = nil
                for i, v in pairs(parent_regs) do
                    if v == deep_child then
                        local ok_try = pcall(debug.setstack, 3, i, 12345)
                        if not ok_try then
                            func_slot = i
                            break
                        end
                    end
                end
                assert(func_slot ~= nil)
                local ok_child_arg, err_child_arg = pcall(debug.setstack, 3, func_slot + 1, "clobbered")
                assert(not ok_child_arg and tostring(err_child_arg):find("stack index out of range", 1, true), tostring(err_child_arg))
                return child_arg
            end
            local function deep_parent(keep)
                local _ = (function(a, b, c, d, e, f) return a + b + c + d + e + f end)(1, 2, 3, 4, 5, 6)
                return deep_child("untouched"), keep
            end
            local dp1, dp2 = deep_parent("kept")
            assert(dp1 == "untouched" and dp2 == "kept")
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn errored_dead_coroutine_is_rejected_and_normal_coroutine_is_inspectable() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            -- 1. Errored dead coroutine (LUA_COERR): ci > base_ci internally,
            -- but coroutine.status == "dead" so getstack/setstack must reject it.
            local dead_err = coroutine.create(function(x)
                return x + nil
            end)
            local ok_err = coroutine.resume(dead_err, 123)
            assert(not ok_err and coroutine.status(dead_err) == "dead")
            for _, lvl in ipairs({ 0, 1 }) do
                local ok_g, err_g = pcall(debug.getstack, dead_err, lvl)
                assert(not ok_g and tostring(err_g):find("stack level out of range", 1, true), tostring(err_g))
                local ok_s, err_s = pcall(debug.setstack, dead_err, lvl, 1, 999)
                assert(not ok_s and tostring(err_s):find("stack level out of range", 1, true), tostring(err_s))
            end

            local dead_explicit = coroutine.create(function(x)
                error("boom")
            end)
            local ok_e2 = coroutine.resume(dead_explicit, 1)
            assert(not ok_e2 and coroutine.status(dead_explicit) == "dead")
            local ok_g2, err_g2 = pcall(debug.getstack, dead_explicit, 1)
            assert(not ok_g2 and tostring(err_g2):find("stack level out of range", 1, true))

            -- 2. Normal coroutine (co1 resuming co2): co2 can read and mutate co1's live frame.
            local co1
            local co2 = coroutine.create(function()
                assert(coroutine.status(co1) == "normal")
                local regs = debug.getstack(co1, 1)
                assert(regs[1] == "from_co1")
                debug.setstack(co1, 1, 1, "mutated_by_co2")
                return "done"
            end)
            co1 = coroutine.create(function(tag)
                local ok_inner, res = coroutine.resume(co2)
                assert(ok_inner and res == "done")
                return tag
            end)
            local ok_norm, final_tag = coroutine.resume(co1, "from_co1")
            assert(ok_norm and final_tag == "mutated_by_co2", tostring(final_tag))
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn hook_and_restore_on_suspended_coroutine_respect_executing_frame_proto() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            -- Case A: co yields inside unhooked outer(); main hooks outer() while co is suspended.
            -- outer's suspended CallInfo->p is still the original Proto, so level 1 must NOT be skipped.
            local function outer_unhooked(secret)
                coroutine.yield("paused")
                return secret
            end
            local co_a = coroutine.create(outer_unhooked)
            local ok_a1, msg_a = coroutine.resume(co_a, "keep_me")
            assert(ok_a1 and msg_a == "paused")
            hookfunction(outer_unhooked, function() return "hooked" end)
            assert(debug.getstack(co_a, 1, 1) == "keep_me")
            debug.setstack(co_a, 1, 1, "updated_keep")
            local ok_a2, res_a = coroutine.resume(co_a)
            assert(ok_a2 and res_a == "updated_keep")
            restorefunction(outer_unhooked)

            -- Case B: co yields inside a hook of hooked_fn; main restores hooked_fn while co is suspended.
            -- The suspended forwarding CallInfo->p still has PEF_HOOK_FORWARD, so level 2 must still be caller.
            local function target_fn(v)
                return v
            end
            hookfunction(target_fn, function(v)
                coroutine.yield("in_hook")
                return v
            end)
            local function caller_b(caller_secret)
                local out = target_fn(caller_secret)
                return caller_secret, out
            end
            local co_b = coroutine.create(caller_b)
            local ok_b1, msg_b = coroutine.resume(co_b, "caller_val")
            assert(ok_b1 and msg_b == "in_hook")
            restorefunction(target_fn)
            assert(debug.getstack(co_b, 2, 1) == "caller_val")
            debug.setstack(co_b, 2, 1, "caller_mutated")
            local ok_b2, res_secret, res_out = coroutine.resume(co_b)
            assert(ok_b2 and res_secret == "caller_mutated" and res_out == "caller_val", tostring(res_secret))
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}

#[test]
fn cross_thread_getstack_preserves_caller_high_slots_and_open_upvalues() -> Result<()> {
    let lua = setup_lua()?;
    let ok: bool = lua
        .load(
            r#"
            -- 1. Open mutable upvalue (CAPTURE_REF) aliasing on a suspended coroutine across GC.
            local co = coroutine.create(function()
                local captured = { tag = "before" }
                if false then
                    captured = { tag = "never" }
                end
                local function reader()
                    return captured.tag
                end
                coroutine.yield(reader)
                return reader(), captured.tag
            end)
            local ok1, reader = coroutine.resume(co)
            assert(ok1 and reader() == "before")
            local cap_slot = nil
            for i, v in pairs(debug.getstack(co, 1)) do
                if type(v) == "table" and v.tag == "before" then
                    cap_slot = i
                    break
                end
            end
            assert(cap_slot ~= nil, "expected captured local on co stack")
            debug.setstack(co, 1, cap_slot, { tag = "after_gc" })
            collectgarbage("collect")
            collectgarbage("collect")
            assert(reader() == "after_gc")
            local ok2, r1, r2 = coroutine.resume(co)
            assert(ok2 and r1 == "after_gc" and r2 == "after_gc")

            -- 2. Calling debug.getstack(other_co, 1) must preserve L's own high slots above L->top.
            local other = coroutine.create(function(v)
                coroutine.yield("ok")
                return v
            end)
            assert(coroutine.resume(other, "other_val"))
            local function reserve_eight(a, b, c, d, e, f, g, h)
                return a + b + c + d + e + f + g + h
            end
            local function caller_with_high_slot()
                local sum = reserve_eight(1, 2, 3, 4, 5, 6, 7, 8)
                local high_idx = 8
                -- Write directly (no pcall) into a temporary register above debug.getstack's call site,
                -- then inspect `other` (which allocates a table on L and may trigger GC).
                debug.setstack(1, high_idx, { survive = true })
                local other_regs = debug.getstack(other, 1, nil)
                assert(other_regs[1] == "other_val")
                local check = debug.getstack(1, high_idx)
                assert(type(check) == "table" and check.survive == true)
                return sum
            end
            assert(caller_with_high_slot() == 36)
            return true
        "#,
        )
        .eval()?;
    assert!(ok);
    Ok(())
}
