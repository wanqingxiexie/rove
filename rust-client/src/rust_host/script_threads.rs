//! Script-owner metadata for scheduler-managed threads.
//!
//! The coroutine's environment is mutable Luau state, so it is not a reliable
//! source of its creator once a script changes its global `script` value. The
//! scheduler keeps the original Instance handle in its weak-key context table.
//! Active source-owned tasks are also visible as direct values in the real VM
//! registry; the entry is removed as soon as the coroutine finishes.

use super::scheduler;
use mlua::{Lua, Table, Thread, Value};
use std::{cell::RefCell, collections::HashSet, ffi::c_void};

#[derive(Default)]
struct ManagedThreadKeys(RefCell<HashSet<usize>>, std::cell::Cell<usize>);

/// Script identity for ordinary Lua coroutines created by a script-owned
/// scheduler task. Weak thread keys keep this metadata from extending a
/// coroutine's lifetime after user code drops it.
struct CoroutineOwners {
    owners: Table,
    started: Table,
}

fn thread_key(thread: &Thread) -> usize {
    thread.to_pointer() as usize
}

/// Retain an active source-owned scheduler thread as a real registry value.
/// Registry entries are bounded by the scheduler's active task limit and are
/// released on completion, error, timeout, or cancellation.
pub(crate) fn retain(lua: &Lua, thread: &Thread) -> mlua::Result<()> {
    let key = thread_key(thread);
    unsafe {
        lua.exec_raw::<()>(thread.clone(), |state| {
            mlua::ffi::lua_pushlightuserdata(state, key as *mut c_void);
            mlua::ffi::lua_pushvalue(state, -2);
            mlua::ffi::lua_rawset(state, mlua::ffi::LUA_REGISTRYINDEX);
        })?;
    }
    if lua.app_data_ref::<ManagedThreadKeys>().is_none() {
        lua.set_app_data(ManagedThreadKeys::default());
    }
    if let Some(keys) = lua.app_data_ref::<ManagedThreadKeys>() {
        keys.0.borrow_mut().insert(key);
    }
    Ok(())
}

fn remove(lua: &Lua, key: usize) -> mlua::Result<()> {
    unsafe {
        lua.exec_raw::<()>((), |state| {
            mlua::ffi::lua_pushlightuserdata(state, key as *mut c_void);
            mlua::ffi::lua_pushnil(state);
            mlua::ffi::lua_rawset(state, mlua::ffi::LUA_REGISTRYINDEX);
        })?;
    }
    if let Some(keys) = lua.app_data_ref::<ManagedThreadKeys>() {
        keys.0.borrow_mut().remove(&key);
    }
    Ok(())
}

/// Drop completed or closed coroutines from the real registry so script
/// inspection does not retain every historical task for the life of the VM.
pub(crate) fn cleanup_finished(lua: &Lua) -> mlua::Result<()> {
    let keys = lua
        .app_data_ref::<ManagedThreadKeys>()
        .map(|keys| {
            let keys = &*keys;
            keys.1.set(0);
            keys.0.borrow().iter().copied().collect::<Vec<_>>()
        })
        .unwrap_or_default();
    cleanup_keys(lua, keys)
}

/// `cleanup_finished` for the threads a scheduler step just resumed (the only ones
/// that can have finished through it), with a full pass once every max(64, threads / 16) calls for
/// threads that finished some other way. A full pass per step was quadratic with
/// thousands of tasks alive, as a big game has while loading.
pub(crate) fn cleanup_resumed(lua: &Lua, resumed: &[usize]) -> mlua::Result<()> {
    let Some((sweep, managed)) = lua.app_data_ref::<ManagedThreadKeys>().map(|keys| {
        let calls = keys.1.get() + 1;
        keys.1.set(calls);
        let set = keys.0.borrow();
        // The full pass walks every managed thread, so space passes out in proportion
        // to how many there are: with a backlog of thousands of queued script callbacks
        // a pass every 64 steps (every task.spawn is a step) cost more than the callbacks.
        let sweep = calls >= (set.len() / 16).max(64) || set.len() <= 64;
        let managed: Vec<usize> = if sweep {
            Vec::new()
        } else {
            resumed.iter().copied().filter(|key| set.contains(key)).collect()
        };
        (sweep, managed)
    }) else {
        return Ok(());
    };
    if sweep {
        return cleanup_finished(lua);
    }
    cleanup_keys(lua, managed)
}

fn cleanup_keys(lua: &Lua, keys: Vec<usize>) -> mlua::Result<()> {
    let mut finished = Vec::new();
    for key in keys {
        let value = unsafe {
            lua.exec_raw::<Value>((), |state| {
                mlua::ffi::lua_pushlightuserdata(state, key as *mut c_void);
                mlua::ffi::lua_rawget(state, mlua::ffi::LUA_REGISTRYINDEX);
            })?
        };
        match value {
            Value::Thread(thread)
                if matches!(
                    thread.status(),
                    mlua::thread::ThreadStatus::Finished | mlua::thread::ThreadStatus::Error
                ) =>
            {
                finished.push(key)
            }
            Value::Nil => finished.push(key),
            _ => {}
        }
    }
    for key in finished {
        remove(lua, key)?;
    }
    Ok(())
}

pub(crate) fn script_for_thread(lua: &Lua, thread: &Thread) -> Option<Value> {
    scheduler::script_for_thread(lua, thread).or_else(|| {
        lua.app_data_ref::<CoroutineOwners>()
            .and_then(|owners| owners.owners.get::<Value>(thread.clone()).ok())
            .filter(|value| !value.is_nil())
    })
}

fn remember_coroutine_owner(lua: &Lua, child: &Thread, parent: &Thread) -> mlua::Result<()> {
    let Some(owner) = script_for_thread(lua, parent) else {
        return Ok(());
    };
    if let Some(owners) = lua.app_data_ref::<CoroutineOwners>() {
        owners.owners.set(child.clone(), owner)?;
    }
    Ok(())
}

pub(crate) fn running_script_ids(lua: &Lua) -> mlua::Result<HashSet<String>> {
    let mut seen = HashSet::new();
    let mut append = |owner: Value| {
        if owner.is_nil() {
            return;
        }
        if let Some(id) = super::world::instance_id(&owner) {
            seen.insert(id);
        }
    };

    let keys = lua
        .app_data_ref::<ManagedThreadKeys>()
        .map(|keys| keys.0.borrow().iter().copied().collect::<Vec<_>>())
        .unwrap_or_default();
    for key in keys {
        let value = unsafe {
            lua.exec_raw::<Value>((), |state| {
                mlua::ffi::lua_pushlightuserdata(state, key as *mut c_void);
                mlua::ffi::lua_rawget(state, mlua::ffi::LUA_REGISTRYINDEX);
            })?
        };
        if let Value::Thread(thread) = value {
            if !matches!(
                thread.status(),
                mlua::thread::ThreadStatus::Finished | mlua::thread::ThreadStatus::Error
            ) {
                if let Some(owner) = script_for_thread(lua, &thread) {
                    append(owner);
                }
            }
        }
    }

    if let Some(owners) = lua.app_data_ref::<CoroutineOwners>() {
        for row in owners.owners.pairs::<Thread, Value>() {
            let (thread, owner) = row?;
            if !owners.started.get::<bool>(thread.clone()).unwrap_or(false) {
                continue;
            }
            if !matches!(
                thread.status(),
                mlua::thread::ThreadStatus::Finished | mlua::thread::ThreadStatus::Error
            ) {
                append(owner);
            }
        }
    }
    Ok(seen)
}

fn current_thread(lua: &Lua) -> mlua::Result<Thread> {
    unsafe {
        lua.exec_raw::<Thread>((), |state| {
            mlua::ffi::lua_pushthread(state);
        })
    }
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    let weak_table = || -> mlua::Result<Table> {
        let table = lua.create_table()?;
        let weak_keys = lua.create_table()?;
        weak_keys.set("__mode", "k")?;
        table.set_metatable(Some(weak_keys))?;
        Ok(table)
    };
    lua.set_app_data(CoroutineOwners {
        owners: weak_table()?,
        started: weak_table()?,
    });

    // Standard coroutines run in a new VM thread, outside the task scheduler.
    // Keep the source Instance attached to that real coroutine so identity
    // queries inside coroutine.create/wrap descendants remain accurate.
    let create_hook = lua.create_function(|lua, thread: Thread| {
        let parent = lua.current_thread();
        remember_coroutine_owner(lua, &thread, &parent)
    })?;
    super::closures::add_coroutine_hook(lua, super::closures::CoroutineHook::Create, create_hook)?;
    let mark_started = lua.create_function(move |lua, thread: Thread| {
        if let Some(owners) = lua.app_data_ref::<CoroutineOwners>() {
            if owners
                .owners
                .get::<Value>(thread.clone())
                .is_ok_and(|owner| !owner.is_nil())
            {
                owners.started.set(thread.clone(), true)?;
            }
        }
        Ok(())
    })?;
    super::closures::add_coroutine_hook(lua, super::closures::CoroutineHook::Resume, mark_started)?;

    let from_thread = lua.create_function(|lua, thread: Thread| {
        Ok(script_for_thread(lua, &thread).unwrap_or(Value::Nil))
    })?;
    super::closures::mark_executor_closure(lua, &from_thread)?;
    globals.set("getscriptfromthread", from_thread)?;
    let calling = lua.create_function(|lua, ()| {
        let thread = current_thread(lua)?;
        Ok(script_for_thread(lua, &thread).unwrap_or(Value::Nil))
    })?;
    super::closures::mark_executor_closure(lua, &calling)?;
    super::closures::set_cname(lua, &calling, "getcallingscript")?;
    globals.set("getcallingscript", calling.clone())?;
    globals.set("getcaller", calling)?;
    if let Ok(Value::Function(current)) = globals.raw_get::<Value>("getcurrentthread") {
        super::closures::set_cname(lua, &current, "getcurrentthread")?;
        globals.set("getthread", current)?;
    }
    // Ownership instrumentation runs inside the native, yieldable entry points,
    // preserving the standard coroutine API's actual C-closure representation.
    super::closures::wrap_coroutine_entries(lua)?;
    Ok(())
}

#[cfg(test)]
#[path = "script_threads_tests.rs"]
mod tests;
