//! A small, in-process signal hub for the local Luau VM.
//!
//! Signal keys are opaque strings. This module has no transport, server, or
//! replicated-world behavior; a host chooses when to call `fire`.

use super::{
    scheduler,
    world::{self, World, WorldRef},
};
use hashbrown::{Equivalent, HashMap as RawHashMap};
use mlua::{
    Function, Lua, MetaMethod, MultiValue, Result, Thread, UserData, UserDataFields,
    UserDataMethods, Value,
};
use std::{
    cell::{Cell, RefCell},
    collections::{hash_map::RandomState, HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    rc::{Rc, Weak},
    sync::Arc,
};

pub type SignalHubRef = Rc<RefCell<SignalHub>>;
type SignalKey = (usize, Arc<str>, Arc<str>);
type ClosedKey = (usize, Arc<str>);

// Roblox has no practical per-signal limit (30,000 Connects and 50,000 Wait
// callers on one BindableEvent run fine on a live server, 2 Dec 2026). This
// only guards memory against a runaway loop.
const MAX_CONNECTIONS: usize = 1 << 20;
const MAX_CLOSED_INSTANCES: usize = 4096;
const INITIAL_CLOSED_SWEEP: usize = 256;

#[derive(Clone, Copy)]
struct SignalKeyRef<'a>(usize, &'a str, &'a str);

impl Hash for SignalKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        self.1.hash(state);
        self.2.hash(state);
    }
}

impl Equivalent<SignalKey> for SignalKeyRef<'_> {
    fn equivalent(&self, key: &SignalKey) -> bool {
        self.0 == key.0 && self.1 == key.1.as_ref() && self.2 == key.2.as_ref()
    }
}

#[derive(Clone, Copy)]
struct ClosedKeyRef<'a>(usize, &'a str);

impl Hash for ClosedKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        self.1.hash(state);
    }
}

impl Equivalent<ClosedKey> for ClosedKeyRef<'_> {
    fn equivalent(&self, key: &ClosedKey) -> bool {
        self.0 == key.0 && self.1 == key.1.as_ref()
    }
}

fn key_ref(key: &SignalKey) -> SignalKeyRef<'_> {
    SignalKeyRef(key.0, &key.1, &key.2)
}

fn shared_instance_id(ctx: &WorldRef, id: &str) -> Arc<str> {
    ctx.try_borrow()
        .ok()
        .and_then(|world| world.nodes.shared_id(id))
        .unwrap_or_else(|| Arc::from(id))
}

fn make_signal_key(ctx: &WorldRef, id: &str, name: &str) -> SignalKey {
    (world_key(ctx), shared_instance_id(ctx, id), Arc::from(name))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct SignalDiagnostics {
    pub active_signal_keys: usize,
    pub active_connections: usize,
    pub waiting_coroutines: usize,
    pub destroyed_instances: usize,
    pub connection_limit_per_signal: usize,
}

fn world_key(ctx: &WorldRef) -> usize {
    Rc::as_ptr(ctx) as usize
}

struct ClosedEntry {
    world: Weak<RefCell<World>>,
    was_in_world: bool,
}

pub struct SignalHub {
    signals: RawHashMap<SignalKey, Vec<ConnectionRecord>, RandomState>,
    closed_instances: RawHashMap<ClosedKey, ClosedEntry, RandomState>,
    closed_order: VecDeque<ClosedKey>,
    closed_sweep_at: usize,
    next_id: u64,
    /// The last full diagnostics pass, reused by `periodic_diagnostics`.
    last_report: Option<(std::time::Instant, SignalDiagnostics)>,
}

impl Default for SignalHub {
    fn default() -> Self {
        Self {
            signals: RawHashMap::with_hasher(RandomState::new()),
            closed_instances: RawHashMap::with_hasher(RandomState::new()),
            closed_order: VecDeque::new(),
            closed_sweep_at: INITIAL_CLOSED_SWEEP,
            next_id: 0,
            last_report: None,
        }
    }
}

#[derive(Clone)]
struct ConnectionRecord {
    id: u64,
    callback: Option<Function>,
    waiter: Option<Thread>,
    creator_thread: Option<Thread>,
    connected: bool,
    enabled: bool,
    once: bool,
    owner: Option<Box<str>>,
    native: bool,
    /// Cleared on Disconnect, so deliveries already queued for this
    /// connection don't start (made on the first fire).
    gate: Option<Rc<Cell<bool>>>,
}

enum Delivery {
    Callback(Function, Option<Thread>, Rc<Cell<bool>>),
    Waiter(Thread),
}

impl ConnectionRecord {
    fn delivery_gate(&mut self) -> Rc<Cell<bool>> {
        self.gate.get_or_insert_with(|| Rc::new(Cell::new(true))).clone()
    }
}

struct SignalHandle {
    key: SignalKey,
    world: Weak<RefCell<World>>,
    hub: Weak<RefCell<SignalHub>>,
}

struct ConnectionHandle {
    key: SignalKey,
    id: u64,
    hub: Weak<RefCell<SignalHub>>,
    foreign: Option<ForeignConnection>,
    /// The record's delivery gate, kept here too so disconnecting a Once
    /// connection whose record is already gone still drops its delivery.
    gate: Option<Rc<Cell<bool>>>,
}

#[derive(Clone)]
struct ForeignConnection {
    actor_id: String,
    generation: u64,
    root_world: Weak<RefCell<World>>,
    instance_class: String,
    instance_id: Arc<str>,
    signal_name: Arc<str>,
    connection_id: u64,
    lua_connection: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ActorConnectionDescriptor {
    pub id: u64,
    #[allow(dead_code)]
    pub enabled: bool,
    pub lua_connection: bool,
}

/// Enumerate genuine records in this VM's hub. Only numeric IDs and booleans
/// cross VM boundaries; callbacks, threads, and Lua values stay in their VM.
pub(crate) fn connection_descriptors(
    lua: &Lua, ctx: &WorldRef, instance_id: &str, signal_name: &str,
) -> Result<Vec<ActorConnectionDescriptor>> {
    let hub = app_hub(lua)?;
    let key = SignalKeyRef(world_key(ctx), instance_id, signal_name);
    let mut state = hub.borrow_mut();
    let mut remove_key = false;
    let out = if let Some(records) = state.signals.get_mut(&key) {
        records.retain(|record| record.is_live(lua));
        maybe_shrink_records(records);
        remove_key = records.is_empty();
        records
            .iter()
            .filter(|record| record.connected || record.waiter.is_some())
            .map(|record| ActorConnectionDescriptor {
                id: record.id,
                enabled: record.connected && record.enabled,
                lua_connection: !record.native,
            })
            .collect()
    } else {
        Vec::new()
    };
    if remove_key {
        state.signals.remove(&key);
        state.maybe_shrink_signals();
    }
    Ok(out)
}

fn maybe_shrink_records(records: &mut Vec<ConnectionRecord>) {
    if records.capacity() > 16 && records.len() * 4 <= records.capacity() {
        records.shrink_to(records.len().saturating_mul(2).max(4));
    }
}

impl SignalHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn records_mut(&mut self, key: &SignalKey) -> &mut Vec<ConnectionRecord> {
        self.signals.entry(key.clone()).or_default()
    }

    /// Prune dead records only when a signal's record count reaches a power of
    /// two (or is small). Pruning on every Connect/Wait made thousands of
    /// waiters on one signal quadratic; this keeps the total work linear while
    /// still bounding dead records to about half the list.
    fn prune_due(&mut self, lua: &Lua, key: SignalKeyRef<'_>) {
        let due = self
            .signals
            .get(&key)
            .is_some_and(|records| records.len() < 64 || records.len().is_power_of_two());
        if due {
            self.prune_ref(lua, key);
        }
    }

    /// Whether another connected record would exceed the memory guard. Counts
    /// only when the list is already that long, so the common case is O(1).
    fn at_connection_limit(&self, key: &SignalKey) -> bool {
        self.signals.get(key).is_some_and(|records| {
            records.len() >= MAX_CONNECTIONS
                && records.iter().filter(|c| c.connected).count() >= MAX_CONNECTIONS
        })
    }

    fn prune_ref(&mut self, lua: &Lua, key: SignalKeyRef<'_>) {
        let remove_key = if let Some(records) = self.signals.get_mut(&key) {
            records.retain(|record| record.is_live(lua));
            maybe_shrink_records(records);
            records.is_empty()
        } else {
            false
        };
        if remove_key {
            self.signals.remove(&key);
            self.maybe_shrink_signals();
        }
    }

    fn maybe_shrink_signals(&mut self) {
        let len = self.signals.len();
        let cap = self.signals.capacity();
        if len == 0 {
            if cap > 8 {
                self.signals.shrink_to_fit();
            }
        } else if cap > 16 && len * 4 <= cap {
            self.signals.shrink_to(len * 2);
        }
    }

    fn prune_closed_instances(&mut self) {
        self.closed_instances.retain(|key, entry| {
            let Some(world) = entry.world.upgrade() else {
                return false;
            };
            if entry.was_in_world {
                if let Ok(state) = world.try_borrow() {
                    if !state.nodes.contains_key(&key.1) {
                        return false;
                    }
                }
            }
            true
        });
        let closed_map = &self.closed_instances;
        self.closed_order.retain(|key| closed_map.contains_key(key));
        self.maybe_shrink_closed();
        // Not clamped to the cap: at the cap the oldest entries are evicted instead, and a
        // threshold pinned there swept the whole table on every further destroy.
        self.closed_sweep_at = self
            .closed_instances
            .len()
            .saturating_mul(2)
            .max(INITIAL_CLOSED_SWEEP);
    }

    fn maybe_shrink_closed(&mut self) {
        let len = self.closed_instances.len();
        let cap = self.closed_instances.capacity();
        if len == 0 {
            if cap > 8 {
                self.closed_instances.shrink_to_fit();
            }
            if self.closed_order.capacity() > 16 {
                self.closed_order.shrink_to_fit();
            }
        } else {
            if cap > 16 && len * 4 <= cap {
                self.closed_instances.shrink_to(len * 2);
            }
            if self.closed_order.capacity() > 32 && self.closed_order.len() * 4 <= self.closed_order.capacity() {
                self.closed_order.shrink_to(self.closed_order.len() * 2);
            }
        }
    }

    fn record_closed_instance(&mut self, ctx: &WorldRef, id: &str) {
        let key_borrow = ClosedKeyRef(world_key(ctx), id);
        let was_in_world = ctx
            .try_borrow()
            .ok()
            .is_some_and(|world| world.nodes.contains_key(id));
        if let Some(existing) = self.closed_instances.get_mut(&key_borrow) {
            existing.was_in_world |= was_in_world;
            return;
        }
        if self.closed_instances.len() >= self.closed_sweep_at {
            self.prune_closed_instances();
        }
        while self.closed_instances.len() >= MAX_CLOSED_INSTANCES {
            let Some(oldest) = self.closed_order.pop_front() else {
                self.closed_instances.clear();
                break;
            };
            self.closed_instances.remove(&oldest);
        }
        let key = (world_key(ctx), shared_instance_id(ctx, id));
        self.closed_instances.insert(
            key.clone(),
            ClosedEntry {
                world: Rc::downgrade(ctx),
                was_in_world,
            },
        );
        self.closed_order.push_back(key);
    }

    #[cfg(test)]
    pub(crate) fn signal_map_len(&self) -> usize {
        self.signals.len()
    }

    #[cfg(test)]
    pub(crate) fn signal_map_capacity(&self) -> usize {
        self.signals.capacity()
    }

    #[cfg(test)]
    pub(crate) fn closed_map_len(&self) -> usize {
        self.closed_instances.len()
    }
}

impl ConnectionRecord {
    fn is_live(&self, lua: &Lua) -> bool {
        self.waiter.as_ref().map_or(self.connected, |thread| scheduler::is_waiting(lua, thread))
    }
}

fn app_hub(lua: &Lua) -> Result<SignalHubRef> {
    lua.app_data_ref::<SignalHubRef>()
        .map(|hub| hub.clone())
        .ok_or_else(|| mlua::Error::RuntimeError("local signal hub is not installed".into()))
}

pub(super) fn is_instance_closed(lua: &Lua, ctx: &WorldRef, id: &str) -> bool {
    lua.app_data_ref::<SignalHubRef>().is_some_and(|hub| {
        hub.borrow()
            .closed_instances
            .contains_key(&ClosedKeyRef(world_key(ctx), id))
    })
}

pub(crate) fn has_listeners(lua: &Lua, ctx: &WorldRef, id: &str, key: &str) -> Result<bool> {
    let hub = app_hub(lua)?;
    let mut hub = hub.borrow_mut();
    let key_ref = SignalKeyRef(world_key(ctx), id, key);
    let mut remove_key = false;
    let has = if let Some(records) = hub.signals.get_mut(&key_ref) {
        records.retain(|record| record.is_live(lua));
        maybe_shrink_records(records);
        remove_key = records.is_empty();
        records
            .iter()
            .any(|r| r.connected && (r.callback.is_some() || r.waiter.is_some()))
    } else {
        false
    };
    if remove_key {
        hub.signals.remove(&key_ref);
        hub.maybe_shrink_signals();
    }
    Ok(has)
}

/// Counts registered local listeners and parked signal waiters. Fired
/// callbacks are scheduler queue entries, not pending signal events.
pub fn diagnostics(lua: &Lua) -> Result<SignalDiagnostics> {
    let hub = app_hub(lua)?;
    let mut hub = hub.borrow_mut();
    hub.signals.retain(|_, records| {
        records.retain(|record| record.is_live(lua));
        maybe_shrink_records(records);
        !records.is_empty()
    });
    hub.maybe_shrink_signals();
    hub.prune_closed_instances();
    let mut result = SignalDiagnostics {
        active_signal_keys: hub
            .signals
            .values()
            .filter(|rows| rows.iter().any(|row| row.connected || row.waiter.is_some()))
            .count(),
        destroyed_instances: hub.closed_instances.len(),
        connection_limit_per_signal: MAX_CONNECTIONS,
        ..SignalDiagnostics::default()
    };
    for record in hub.signals.values().flatten() {
        if record.connected && (record.callback.is_some() || record.native) {
            result.active_connections += 1;
        }
        if record.waiter.is_some() {
            result.waiting_coroutines += 1;
        }
    }
    Ok(result)
}

/// How long `periodic_diagnostics` reuses a full pass.
const DIAGNOSTICS_REUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// `diagnostics` for a report sent every frame: a full pass re-checks every listener and
/// every destroyed instance (up to 4,096) against the world, so it runs at most once a
/// second and the counts in between are that pass's.
pub fn periodic_diagnostics(lua: &Lua, now: std::time::Instant) -> Result<SignalDiagnostics> {
    let hub = app_hub(lua)?;
    if let Some((at, report)) = hub.borrow().last_report {
        if now.saturating_duration_since(at) < DIAGNOSTICS_REUSE {
            return Ok(report);
        }
    }
    let report = diagnostics(lua)?;
    hub.borrow_mut().last_report = Some((now, report));
    Ok(report)
}

fn normalize_lua_errors(lua: &Lua, function: Function) -> Result<Function> {
    let factory: Function = lua
        .load(
            "return function(core) return function(...)\n\
            local result = table.pack(pcall(core, ...))\n\
            if not result[1] then error(tostring(result[2]), 2) end\n\
            return table.unpack(result, 2, result.n)\n\
        end end",
        )
        .eval()?;
    factory.call(function)
}

/// Return a handle for an opaque, world-scoped local event identifier.
pub fn signal(lua: &Lua, ctx: &WorldRef, id: &str, key: &str) -> Result<Value> {
    let hub = app_hub(lua)?;
    Ok(Value::UserData(lua.create_userdata(SignalHandle {
        key: make_signal_key(ctx, id, key),
        world: Rc::downgrade(ctx),
        hub: Rc::downgrade(&hub),
    })?))
}

/// Return a signal's canonical target and key only when the handle belongs to
/// the currently installed SignalHub and this exact world. Compatibility APIs
/// must never accept a structurally similar userdata from another VM.
pub(crate) fn replicated_key(
    lua: &Lua,
    ctx: &WorldRef,
    value: &Value,
) -> Result<(Arc<str>, Arc<str>)> {
    let Value::UserData(data) = value else {
        return Err(mlua::Error::RuntimeError("RBXScriptSignal expected".into()));
    };
    let handle = data
        .borrow::<SignalHandle>()
        .map_err(|_| mlua::Error::RuntimeError("RBXScriptSignal expected".into()))?;
    let world = handle.world.upgrade()
        .ok_or_else(|| mlua::Error::RuntimeError("signal world has been released".into()))?;
    let hub = handle.hub.upgrade()
        .ok_or_else(|| mlua::Error::RuntimeError("signal hub has been released".into()))?;
    let installed = app_hub(lua)?;
    if !Rc::ptr_eq(&world, ctx) || !Rc::ptr_eq(&hub, &installed)
        || handle.key.0 != world_key(ctx) {
        return Err(mlua::Error::RuntimeError("signal belongs to a different Luau world".into()));
    }
    Ok((handle.key.1.clone(), handle.key.2.clone()))
}

/// Connect with an explicit host-owned cleanup tag. Ordinary Lua `Connect`
/// connections have no owner tag; hosts can use this helper for job cleanup.
pub fn connect_owned(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    callback: Function,
    owner: impl Into<String>,
    once: bool,
) -> Result<u64> {
    world::watch_property_signal(lua, ctx, id, key)?;
    let hub = app_hub(lua)?;
    let mut hub = hub.borrow_mut();
    let signal_key = make_signal_key(ctx, id, key);
    // The engine accepts new connections on a destroyed instance; they simply
    // may never fire. Games rely on this when re-registering handlers.
    hub.prune_due(lua, key_ref(&signal_key));
    if hub.at_connection_limit(&signal_key) {
        return Err(mlua::Error::RuntimeError(
            "signal connection limit reached".into(),
        ));
    }
    hub.next_id = hub.next_id.wrapping_add(1).max(1);
    let conn_id = hub.next_id;
    let owner_str: String = owner.into();
    hub.records_mut(&signal_key).push(ConnectionRecord {
        id: conn_id,
        callback: Some(callback),
        waiter: None,
        creator_thread: Some(lua.current_thread()),
        connected: true,
        enabled: true,
        once,
        owner: Some(owner_str.into_boxed_str()),
        native: false,
        gate: None,
    });
    Ok(conn_id)
}

/// Add an engine-owned record without a Luau callback. It appears in
/// GetConnections and respects Enabled/Disconnect, while ordinary fires do
/// not invoke it as a fake engine event.
/// Owner of the stand-in connections Roblox's own CoreScripts hold on a real
/// client (the backpack UI listens to the local Backpack). They come from
/// another Luau state, so getconnections reports them as foreign Luau
/// connections with no Function or Thread (sUNC getconnections checks
/// LocalPlayer.Backpack.ChildAdded).
pub const CORESCRIPT_OWNER: &str = "engine:corescript";

fn is_corescript_record(record: &ConnectionRecord) -> bool {
    record.native && record.owner.as_deref() == Some(CORESCRIPT_OWNER)
}

pub fn connect_native(
    lua: &Lua,
    ctx: &WorldRef,
    instance_id: &str,
    key: &str,
    owner: impl Into<String>,
) -> Result<u64> {
    let hub = app_hub(lua)?;
    let mut hub = hub.borrow_mut();
    let world_id = world_key(ctx);
    let destroyed_in_world = ctx.try_borrow().ok().is_some_and(|world| {
        world.nodes.contains_key(instance_id) && !world.nodes.is_live(instance_id)
    });
    if destroyed_in_world
        || hub
            .closed_instances
            .contains_key(&ClosedKeyRef(world_id, instance_id))
    {
        return Err(mlua::Error::RuntimeError(
            "cannot connect to a destroyed local instance".into(),
        ));
    }
    let signal_key = make_signal_key(ctx, instance_id, key);
    hub.prune_due(lua, key_ref(&signal_key));
    if hub.at_connection_limit(&signal_key) {
        return Err(mlua::Error::RuntimeError(
            "signal connection limit reached".into(),
        ));
    }
    hub.next_id = hub.next_id.wrapping_add(1).max(1);
    let conn_id = hub.next_id;
    let owner_str: String = owner.into();
    hub.records_mut(&signal_key).push(ConnectionRecord {
        id: conn_id,
        callback: None,
        waiter: None,
        creator_thread: None,
        connected: true,
        enabled: true,
        once: false,
        owner: Some(owner_str.into_boxed_str()),
        native: true,
        gate: None,
    });
    Ok(conn_id)
}

/// Return whether an owner-tagged connection is present and enabled. This is
/// used for native local signal subscriptions whose behavior must respect the
/// same `Enabled` and `Disconnect` controls as GetConnections handles.
pub fn owned_status(
    lua: &Lua,
    ctx: &WorldRef,
    id: &str,
    key: &str,
    owner: &str,
) -> Result<Option<(bool, bool)>> {
    let hub = app_hub(lua)?;
    let hub = hub.borrow();
    let key_ref = SignalKeyRef(world_key(ctx), id, key);
    Ok(hub.signals.get(&key_ref).and_then(|rows| {
        rows.iter()
            .find(|row| row.owner.as_deref() == Some(owner))
            .map(|row| (row.connected, row.enabled))
    }))
}

/// Remove all connections registered by a specific engine-owned subscription.
pub fn disconnect_owned(lua: &Lua, ctx: &WorldRef, id: &str, key: &str, owner: &str) -> Result<()> {
    let hub = app_hub(lua)?;
    let mut state = hub.borrow_mut();
    let key_ref = SignalKeyRef(world_key(ctx), id, key);
    let remove_key = if let Some(rows) = state.signals.get_mut(&key_ref) {
        rows.retain(|row| row.owner.as_deref() != Some(owner));
        maybe_shrink_records(rows);
        rows.is_empty()
    } else {
        false
    };
    if remove_key {
        state.signals.remove(&key_ref);
        state.maybe_shrink_signals();
    }
    Ok(())
}

/// Disconnect connections created by a host-owned job. This also clears
/// disabled and one-shot records, avoiding stale callback retention.
pub fn cleanup_owner(lua: &Lua, owner: &str) -> Result<usize> {
    let hub = app_hub(lua)?;
    let mut hub = hub.borrow_mut();
    let mut removed = 0;
    hub.signals.retain(|_, records| {
        let before = records.len();
        records.retain(|c| c.owner.as_deref() != Some(owner));
        removed += before - records.len();
        maybe_shrink_records(records);
        !records.is_empty()
    });
    if removed > 0 {
        hub.maybe_shrink_signals();
    }
    Ok(removed)
}

/// Drop an instance's callbacks and wake parked Wait coroutines with an empty
/// tuple so destroying a node cannot leave scheduler tasks parked forever.
pub fn cleanup_instance(lua: &Lua, ctx: &WorldRef, id: &str) -> Result<usize> {
    let hub = app_hub(lua)?;
    let world_id = world_key(ctx);
    let waiters = {
        let mut state = hub.borrow_mut();
        state.record_closed_instance(ctx, id);
        let mut waiters = Vec::new();
        let before = state.signals.len();
        state.signals.retain(|key, records| {
            if key.0 == world_id && key.1.as_ref() == id {
                waiters.extend(records.drain(..).filter_map(|record| record.waiter));
                false
            } else {
                true
            }
        });
        if state.signals.len() != before {
            state.maybe_shrink_signals();
        }
        waiters
    };
    let mut count = 0;
    let mut first_error = None;
    for thread in waiters {
        if !scheduler::is_waiting(lua, &thread) {
            continue;
        }
        count += 1;
        if let Err(error) = scheduler::resume(lua, thread, MultiValue::new()) {
            first_error.get_or_insert(error);
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(count)
}

/// Whether firing this signal can reach an enabled callback or parked waiter.
/// Incoming event arguments need not be materialized when no script receives them.
pub(super) fn has_receivers(lua: &Lua, ctx: &WorldRef, id: &str, key: &str) -> Result<bool> {
    let hub = app_hub(lua)?;
    let key_ref = SignalKeyRef(world_key(ctx), id, key);
    let mut state = hub.borrow_mut();
    let mut remove_key = false;
    let has = if let Some(records) = state.signals.get_mut(&key_ref) {
        records.retain(|record| record.is_live(lua));
        maybe_shrink_records(records);
        remove_key = records.is_empty();
        records.iter().any(|record| {
            record.connected
                && record.enabled
                && !record.native
                && (record.callback.is_some() || record.waiter.is_some())
        })
    } else {
        false
    };
    if remove_key {
        state.signals.remove(&key_ref);
        state.maybe_shrink_signals();
    }
    Ok(has)
}

/// A receipt needs only IDs of subscribed hierarchy signals, never cloned Lua
/// callbacks or a persistent index of every instance in the world.
pub(super) fn observed_ids(lua: &Lua, ctx: &WorldRef, names: &[&str]) -> HashMap<String, HashSet<String>> {
    let Some(hub) = lua.app_data_ref::<SignalHubRef>().map(|hub| hub.clone()) else { return HashMap::new() };
    let mut observed = HashMap::<String, HashSet<String>>::new();
    let expected_world = world_key(ctx);
    for ((owner, id, name), records) in &hub.borrow().signals {
        if *owner == expected_world && names.contains(&name.as_ref()) && records.iter().any(|record| {
            record.connected && record.enabled && !record.native && record.is_live(lua)
                && (record.callback.is_some() || record.waiter.is_some())
        }) {
            if let Some(ids) = observed.get_mut(name.as_ref()) {
                ids.insert(id.as_ref().to_owned());
            } else {
                let mut ids = HashSet::new();
                ids.insert(id.as_ref().to_owned());
                observed.insert(name.as_ref().to_owned(), ids);
            }
        }
    }
    observed
}

/// Fire a synthetic local event, preserving the full Luau argument tuple.
/// Callbacks are queued on the local scheduler; waiters resume with that tuple.
pub fn fire(lua: &Lua, ctx: &WorldRef, id: &str, key: &str, args: MultiValue) -> Result<()> {
    let hub = app_hub(lua)?;
    let key_ref = SignalKeyRef(world_key(ctx), id, key);
    let mut deliveries = Vec::new();
    {
        let mut state = hub.borrow_mut();
        let remove_key = if let Some(records) = state.signals.get_mut(&key_ref) {
            records.retain(|record| record.is_live(lua));
            // Roblox (checked) runs an event's handlers newest connection
            // first, :Wait() callers in that same order among them.
            for record in records.iter_mut().rev() {
                if !record.connected || !record.enabled || record.native {
                    continue;
                }
                if record.once {
                    // Disconnect before scheduling to make reentrant fires safe.
                    record.connected = false;
                }
                if let Some(callback) = record.callback.clone() {
                    let gate = record.delivery_gate();
                    deliveries.push(Delivery::Callback(callback, record.creator_thread.clone(), gate));
                } else if let Some(thread) = record.waiter.take() {
                    record.connected = false;
                    deliveries.push(Delivery::Waiter(thread));
                }
            }
            records.retain(|r| r.connected || r.waiter.is_some());
            maybe_shrink_records(records);
            records.is_empty()
        } else {
            false
        };
        if remove_key {
            state.signals.remove(&key_ref);
            state.maybe_shrink_signals();
        }
    }
    // Roblox drops event handlers past 80 nested deferred resumptions (a
    // handler that fires the event that started it, again and again; task.defer
    // counts too) and warns once.
    let depth = scheduler::current_depth(lua) + 1;
    let mut warned = false;
    for delivery in deliveries {
        match delivery {
            Delivery::Callback(callback, creator_thread, gate) => {
                if depth > scheduler::MAX_REENTRY_DEPTH {
                    if !warned {
                        warned = true;
                        let warn: Option<mlua::Function> = lua.globals().get("warn").ok();
                        if let Some(warn) = warn {
                            let _ = warn.call::<()>(format!(
                                "Maximum event re-entrancy depth exceeded for {key}"
                            ));
                        }
                    }
                    continue;
                }
                scheduler::enqueue_gated(
                    lua,
                    callback,
                    args.clone(),
                    creator_thread.as_ref(),
                    gate,
                    depth,
                )?;
            }
            Delivery::Waiter(thread) => {
                if scheduler::is_waiting(lua, &thread) {
                    scheduler::resume(lua, thread, args.clone())?;
                }
            }
        }
    }
    Ok(())
}


fn signal_from_value(lua: &Lua, value: Value) -> Result<(SignalHandle, SignalHubRef)> {
    let Value::UserData(data) = value else {
        return Err(mlua::Error::RuntimeError("RBXScriptSignal expected".into()));
    };
    let handle = data.borrow::<SignalHandle>()?;
    let hub = handle
        .hub
        .upgrade()
        .ok_or_else(|| mlua::Error::RuntimeError("local signal hub has been released".into()))?;
    let installed = app_hub(lua)?;
    if !Rc::ptr_eq(&hub, &installed) {
        return Err(mlua::Error::RuntimeError(
            "signal belongs to a different Luau world".into(),
        ));
    }
    Ok((
        SignalHandle {
            key: handle.key.clone(),
            world: handle.world.clone(),
            hub: handle.hub.clone(),
        },
        hub,
    ))
}

fn is_destroyed(handle: &SignalHandle, hub: &SignalHubRef) -> bool {
    if hub
        .borrow()
        .closed_instances
        .contains_key(&ClosedKeyRef(handle.key.0, &handle.key.1))
    {
        return true;
    }
    let Some(world) = handle.world.upgrade() else {
        return true;
    };
    let world = world.borrow();
    world.nodes.contains_key(&handle.key.1) && !world.nodes.is_live(&handle.key.1)
}

/// Local counterpart of the executor compatibility global. It queues authored
/// local callbacks as independent tracked coroutines and resumes existing
/// waiters; native-only records such as Player.Idled are deliberately ignored.
/// Queuing is important here: listeners must not inherit the caller's active
/// Luau stack, while creator context and the normal yield/budget rules remain
/// attached to each callback.
fn firesignal(lua: &Lua, args: MultiValue) -> Result<()> {
    let mut args = args;
    let signal_value = args.pop_front().unwrap_or(Value::Nil);
    let (handle, hub) = signal_from_value(lua, signal_value)?;
    if is_destroyed(&handle, &hub) {
        return Ok(());
    }
    // Connections made in Actor VMs to the same instance's signal run too, each
    // in its own Actor with the arguments copied across like any cross-VM event.
    if let Some(world) = handle.world.upgrade() {
        super::actors::firesignal_in_actors(lua, &world, &handle.key.1, &handle.key.2, &args)?;
    }
    deliver_firesignal(lua, &hub, key_ref(&handle.key), args)
}

/// `firesignal` for the connections this VM made to `id`'s `key` signal in
/// `ctx` (an Actor VM receiving a root VM's firesignal).
pub(crate) fn firesignal_local(lua: &Lua, ctx: &WorldRef, id: &str, key: &str, args: MultiValue) -> Result<()> {
    let hub = app_hub(lua)?;
    deliver_firesignal(lua, &hub, SignalKeyRef(world_key(ctx), id, key), args)
}

fn deliver_firesignal(lua: &Lua, hub: &SignalHubRef, kref: SignalKeyRef<'_>, args: MultiValue) -> Result<()> {
    let mut deliveries = Vec::new();
    {
        let mut state = hub.borrow_mut();
        state.prune_ref(lua, kref);
        let ids = state
            .signals
            .get(&kref)
            .into_iter()
            .flatten()
            .rev()
            .filter(|record| record.connected && record.enabled && !record.native)
            .map(|record| record.id)
            .collect::<Vec<_>>();
        let remove_key = if let Some(records) = state.signals.get_mut(&kref) {
            for id in ids {
                let Some(record) = records.iter_mut().find(|record| record.id == id) else {
                    continue;
                };
                if !record.connected || !record.enabled || record.native {
                    continue;
                }
                if record.once {
                    record.connected = false;
                }
                if let Some(callback) = record.callback.clone() {
                    let gate = record.delivery_gate();
                    deliveries.push(Delivery::Callback(callback, record.creator_thread.clone(), gate));
                } else if let Some(thread) = record.waiter.take() {
                    record.connected = false;
                    deliveries.push(Delivery::Waiter(thread));
                }
            }
            records.retain(|record| record.connected || record.waiter.is_some());
            maybe_shrink_records(records);
            records.is_empty()
        } else {
            false
        };
        if remove_key {
            state.signals.remove(&kref);
            state.maybe_shrink_signals();
        }
    }
    for delivery in deliveries {
        match delivery {
            Delivery::Callback(callback, creator_thread, gate) => {
                scheduler::enqueue_gated(lua, callback, args.clone(), creator_thread.as_ref(), gate, scheduler::current_depth(lua) + 1)?;
            }
            Delivery::Waiter(thread) => {
                if scheduler::is_waiting(lua, &thread) {
                    scheduler::resume(lua, thread, args.clone())?;
                }
            }
        }
    }
    Ok(())
}

fn getconnections(lua: &Lua, signal_value: Value) -> Result<mlua::Table> {
    let (handle, hub) = signal_from_value(lua, signal_value)?;
    hub.borrow_mut().prune_ref(lua, key_ref(&handle.key));
    let ids = if is_destroyed(&handle, &hub) {
        Vec::new()
    } else {
        hub.borrow()
            .signals
            .get(&handle.key)
            .into_iter()
            .flatten()
            .rev()
            .filter(|record| record.connected || record.waiter.is_some())
            .map(|record| record.id)
            .collect::<Vec<_>>()
    };
    let result = lua.create_table_with_capacity(ids.len(), 0)?;
    let mut index = 0usize;
    for id in ids {
        index += 1;
        result.raw_set(index, lua.create_userdata(ConnectionHandle {
            key: handle.key.clone(), id, hub: Rc::downgrade(&hub), foreign: None, gate: None,
        })?)?;
    }
    let Some(root_world) = handle.world.upgrade() else { return Ok(result) };
    let root_class = {
        let world = root_world.borrow();
        if !handle.key.1.starts_with("local:")
            && world.nodes.is_live(&handle.key.1)
            && world.nodes.server_owned(&handle.key.1) == Some(true)
        {
            world.nodes.class_name(&handle.key.1).map(str::to_owned)
        } else {
            None
        }
    };
    // Only shared received instances have identity across Actor worlds. Local
    // IDs can collide only within one VM and are intentionally excluded.
    if let Some(root_class) = root_class {
        for (actor_id, generation, descriptor) in super::actors::foreign_connections(
            lua, &root_world, &handle.key.1, &root_class, &handle.key.2,
        )? {
            index += 1;
            result.raw_set(index, lua.create_userdata(ConnectionHandle {
                key: handle.key.clone(), id: descriptor.id, hub: Rc::downgrade(&hub), gate: None,
                foreign: Some(ForeignConnection {
                    actor_id, generation, root_world: Rc::downgrade(&root_world),
                    instance_class: root_class.clone(), instance_id: handle.key.1.clone(),
                    signal_name: handle.key.2.clone(), connection_id: descriptor.id, lua_connection: descriptor.lua_connection,
                }),
            })?)?;
        }
    }
    Ok(result)
}

fn register_waiter(lua: &Lua, key: SignalKey, hub: Weak<RefCell<SignalHub>>) -> Result<()> {
    let thread = lua.current_thread();
    let hub = hub
        .upgrade()
        .ok_or_else(|| mlua::Error::RuntimeError("local signal hub has been released".into()))?;
    {
        let mut state = hub.borrow_mut();
        state.prune_due(lua, key_ref(&key));
        if state.at_connection_limit(&key) {
            return Err(mlua::Error::RuntimeError(
                "signal connection limit reached".into(),
            ));
        }
        state.next_id = state.next_id.wrapping_add(1).max(1);
        let id = state.next_id;
        state.records_mut(&key).push(ConnectionRecord {
            id,
            callback: None,
            waiter: Some(thread.clone()),
            creator_thread: Some(thread.clone()),
            connected: true,
            enabled: true,
            once: false,
            owner: None,
            native: false,
            gate: None,
        });
    }
    scheduler::park(lua, &thread)?;
    Ok(())
}

impl UserData for SignalHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_meta_field("__type", "RBXScriptSignal");
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, this, key: String| {
            match key.as_str() {
                "Connect" | "connect" | "Once" | "ConnectParallel" => {
                    let once = key == "Once";
                    let name = key.clone();
                    // Like Roblox, the method checks its first argument is a
                    // signal and connects to that one; without a function it
                    // still returns a connection.
                    let f = lua.create_function(move |lua, args: MultiValue| {
                        // Roblox (checked): ConnectParallel outside an Actor
                        // fails before any argument check, and a call with no
                        // arguments at all is a "missing argument" error.
                        if name == "ConnectParallel" && super::actors::actor_id(lua).is_none() {
                            return Err(mlua::Error::RuntimeError(
                                "Function Event.ConnectParallel can only be used inside scripts".into(),
                            ));
                        }
                        let Some(first) = args.front().cloned() else {
                            return Err(mlua::Error::RuntimeError(format!(
                                "missing argument #1 to '{name}' (RBXScriptSignal expected)"
                            )));
                        };
                        let signal = match &first {
                            Value::UserData(ud) => ud.borrow::<SignalHandle>().ok().map(|h| (h.key.clone(), h.hub.clone(), h.world.clone())),
                            _ => None,
                        };
                        let Some((signal_key, weak, world)) = signal else {
                            return Err(mlua::Error::RuntimeError(format!(
                                "invalid argument #1 to '{name}' (RBXScriptSignal expected, got {})",
                                world::luau_typeof(lua, &first)
                            )));
                        };
                        let callback = match args.get(1) {
                            Some(Value::Function(f)) => Some(f.clone()),
                            _ => None,
                        };
                        let hub = weak.upgrade().ok_or_else(|| {
                            mlua::Error::RuntimeError("local signal hub has been released".into())
                        })?;
                        if let Some(world) = world.upgrade() {
                            world::watch_property_signal(lua, &world, &signal_key.1, &signal_key.2)?;
                        }
                        lua.create_userdata(connect_to(lua, &hub, &signal_key, callback, once)?)
                    })?;
                    Ok(Value::Function(named_native(lua, f, &key)?))
                }
                "Wait" | "wait" => {
                    let method = key.clone();
                    let weak = this.hub.clone();
                    let key = this.key.clone();
                    let world = this.world.clone();
                    let _ = (&weak, &world);
                    let wname = method.clone();
                    let register = lua.create_function(move |lua, args: MultiValue| {
                        let Some(first) = args.front().cloned() else {
                            return Err(mlua::Error::RuntimeError(format!(
                                "missing argument #1 to '{wname}' (RBXScriptSignal expected)"
                            )));
                        };
                        let signal = match &first {
                            Value::UserData(ud) => ud.borrow::<SignalHandle>().ok().map(|h| (h.key.clone(), h.hub.clone(), h.world.clone())),
                            _ => None,
                        };
                        let Some((key, weak, world)) = signal else {
                            return Err(mlua::Error::RuntimeError(format!(
                                "invalid argument #1 to '{wname}' (RBXScriptSignal expected, got {})",
                                world::luau_typeof(lua, &first)
                            )));
                        };
                        if let Some(world) = world.upgrade() {
                            world::watch_property_signal(lua, &world, &key.1, &key.2)?;
                        }
                        register_waiter(lua, key.clone(), weak.clone())
                    })?;
                    Ok(Value::Function(super::closures::register_then_yield(lua, register, &method)?))
                }
                "GetConnections" => {
                    let weak = this.hub.clone();
                    let key = this.key.clone();
                    let core = lua.create_function(move |lua, _: MultiValue| {
                        let hub = weak.upgrade().ok_or_else(|| {
                            mlua::Error::RuntimeError("local signal hub has been released".into())
                        })?;
                        hub.borrow_mut().prune_ref(lua, key_ref(&key));
                        let ids: Vec<u64> = hub
                            .borrow()
                            .signals
                            .get(&key)
                            .into_iter()
                            .flatten()
                            .filter(|r| r.connected)
                            .map(|r| r.id)
                            .collect();
                        let result = lua.create_table_with_capacity(ids.len(), 0)?;
                        for (i, id) in ids.iter().enumerate() {
                            result.raw_set(
                                i + 1,
                                lua.create_userdata(ConnectionHandle {
                                    key: key.clone(),
                                    id: *id,
                                    hub: Rc::downgrade(&hub), foreign: None, gate: None,
                                })?,
                            )?;
                        }
                        Ok(result)
                    })?;
                    Ok(Value::Function(normalize_lua_errors(lua, core)?))
                }
                _ => Err(mlua::Error::RuntimeError(format!(
                    "{key} is not a valid member of RBXScriptSignal"
                ))),
            }
        });
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let name: &str = &this.key.2;
            // Roblox (checked): GetAttributeChangedSignal("a b") is
            // "Signal a bAttributeChanged".
            Ok(if let Some(property) = name.strip_prefix("property:") {
                format!("Signal {property}Changed")
            } else if let Some(attribute) = name.strip_prefix("attribute:") {
                format!("Signal {attribute}AttributeChanged")
            } else {
                format!("Signal {name}")
            })
        });
        // A new signal object comes back on every access, but two of them are
        // equal when they are the same event of the same instance (Roblox:
        // game.Changed == game.Changed, rawequal is false).
        methods.add_meta_method(MetaMethod::Eq, |_, this, other: mlua::Value| {
            Ok(match other {
                mlua::Value::UserData(ud) => ud
                    .borrow::<SignalHandle>()
                    .map(|o| o.key == this.key)
                    .unwrap_or(false),
                _ => false,
            })
        });
    }
}

/// A Rust function given the debug name `name` in place (a native function
/// named like Roblox's own method), without a wrapper frame.
fn named_native(lua: &Lua, f: Function, name: &str) -> Result<Function> {
    let one = lua.create_table()?;
    one.raw_set(name, f.clone())?;
    super::closures::name_unnamed(lua, one)?;
    Ok(f)
}

fn connect_to(
    lua: &Lua,
    hub: &SignalHubRef,
    key: &SignalKey,
    callback: Option<Function>,
    once: bool,
) -> Result<ConnectionHandle> {
    let mut state = hub.borrow_mut();
    state.prune_ref(lua, key_ref(key));
    let active = state
        .signals
        .get(key)
        .map_or(0, |v| v.iter().filter(|c| c.connected).count());
    if active >= MAX_CONNECTIONS {
        return Err(mlua::Error::RuntimeError(
            "signal connection limit reached".into(),
        ));
    }
    state.next_id = state.next_id.wrapping_add(1).max(1);
    let id = state.next_id;
    let gate = Rc::new(Cell::new(true));
    state.records_mut(key).push(ConnectionRecord {
        id,
        callback,
        waiter: None,
        creator_thread: Some(lua.current_thread()),
        connected: true,
        enabled: true,
        once,
        owner: None,
        native: false,
        gate: Some(gate.clone()),
    });
    Ok(ConnectionHandle {
        key: key.clone(),
        id,
        hub: Rc::downgrade(hub), foreign: None, gate: Some(gate),
    })
}

impl UserData for ConnectionHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_meta_field("__type", "RBXScriptConnection");
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, this, key: String| {
            if matches!(key.as_str(), "Disconnect" | "disconnect") {
                let method = key.clone();
                let key = this.key.clone();
                let id = this.id;
                let weak = this.hub.clone();
                let foreign = this.foreign.clone();
                let _ = (&key, id, &weak, &foreign);
                let name = method.clone();
                let f = lua.create_function(move |lua, args: MultiValue| {
                    let first = args.front().cloned().unwrap_or(Value::Nil);
                    let conn = match &first {
                        Value::UserData(ud) => ud.borrow::<ConnectionHandle>().ok().map(|c| ConnectionHandle {
                            key: c.key.clone(), id: c.id, hub: c.hub.clone(), foreign: c.foreign.clone(), gate: c.gate.clone(),
                        }),
                        _ => None,
                    };
                    let Some(conn) = conn else {
                        return Err(mlua::Error::RuntimeError(format!(
                            "invalid argument #1 to '{name}' (RBXScriptConnection expected, got {})",
                            world::luau_typeof(lua, &first)
                        )));
                    };
                    disconnect(lua, &conn)
                })?;
                return Ok(Value::Function(named_native(lua, f, &method)?));
            }
            let hub = this.hub.upgrade().ok_or_else(|| {
                mlua::Error::RuntimeError("local signal hub has been released".into())
            })?;
            let state = hub.borrow();
            let record = state
                .signals
                .get(&this.key)
                .into_iter()
                .flatten()
                .find(|r| r.id == this.id);
            match key.as_str() {
                "Connected" => Ok(Value::Boolean(if let Some(foreign) = &this.foreign {
                    foreign_status(lua, foreign).is_some_and(|(connected, _)| connected)
                } else { record.is_some_and(|r| r.connected) })),
                "Enabled" => Ok(Value::Boolean(if let Some(foreign) = &this.foreign {
                    foreign_status(lua, foreign).is_some_and(|(connected, enabled)| connected && enabled)
                } else { record.is_some_and(|r| r.connected && r.enabled) })),
                "ForeignState" => Ok(Value::Boolean(this.foreign.is_some() || record.is_some_and(is_corescript_record))),
                "LuaConnection" => Ok(Value::Boolean(this.foreign.as_ref().map_or_else(
                    || record.is_some_and(|r| !r.native || is_corescript_record(r)), |foreign| foreign.lua_connection))),
                "Function" => Ok(if this.foreign.is_some() { Value::Nil } else { record
                    .and_then(|r| r.callback.clone()).map(Value::Function).unwrap_or(Value::Nil) }),
                "Thread" => Ok(if this.foreign.is_some() { Value::Nil } else { record
                    .and_then(|r| r.creator_thread.clone()).map(Value::Thread).unwrap_or(Value::Nil) }),
                _ => Err(mlua::Error::RuntimeError(format!(
                    "{key} is not a valid member of RBXScriptConnection"
                ))),
            }
        });
        methods.add_meta_method(MetaMethod::ToString, |_, _, ()| Ok("Connection"));
        methods.add_meta_method_mut(
            MetaMethod::NewIndex,
            |lua, this, (key, value): (Value, Value)| {
                let key = match &key {
                    Value::String(s) => s.to_string_lossy().to_string(),
                    Value::Number(_) | Value::Integer(_) => {
                        lua.coerce_string(key.clone())?.map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
                    }
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "invalid argument #2 (string expected, got {})",
                            super::world::luau_typeof(lua, other)
                        )))
                    }
                };
                if key != "Enabled" {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{key} is not a valid member of RBXScriptConnection"
                    )));
                }
                let value = match value {
                    Value::Boolean(b) => b,
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "invalid argument #3 (boolean expected, got {})",
                            super::world::luau_typeof(lua, &other)
                        )))
                    }
                };
                if let Some(foreign) = &this.foreign { return set_foreign_enabled(lua, foreign, value); }
                let Some(hub) = this.hub.upgrade() else { return Ok(()) };
                if let Some(record) = hub.borrow_mut().signals.get_mut(&this.key).into_iter().flatten().find(|r| r.id == this.id) { record.enabled = value; }
                Ok(())
            },
        );
        // Disconnect is resolved by __index (a named native that checks its argument).
        methods.add_method("disconnect", |lua, this, ()| disconnect(lua, this));
        methods.add_method("Enable", |lua, this, ()| set_enabled(lua, this, true));
        methods.add_method("Disable", |lua, this, ()| set_enabled(lua, this, false));
        methods.add_method("Fire", |lua, this, args: MultiValue| {
            fire_connection(lua, this, args, false)
        });
        methods.add_method("Defer", |lua, this, args: MultiValue| {
            fire_connection(lua, this, args, true)
        });
    }
}

fn foreign_status(lua: &Lua, foreign: &ForeignConnection) -> Option<(bool, bool)> {
    let root = foreign.root_world.upgrade()?;
    let actor_id = foreign.actor_id.clone(); let generation = foreign.generation;
    super::actors::with_actor_generation_world(lua, &actor_id, generation, |actor_lua, actor_world| {
        if !foreign_world_matches(&root, actor_world, foreign) { return Ok(None); }
        let hub = app_hub(actor_lua)?;
        let key_ref = SignalKeyRef(world_key(actor_world), &foreign.instance_id, &foreign.signal_name);
        hub.borrow_mut().prune_ref(actor_lua, key_ref);
        let state = hub.borrow();
        Ok(state.signals.get(&key_ref).into_iter().flatten().find(|r| r.id == foreign.connection_id)
            .map(|r| (r.connected || r.waiter.is_some(), r.connected && r.enabled)))
    }).ok().flatten().flatten()
}

fn foreign_world_matches(root: &WorldRef, actor: &WorldRef, foreign: &ForeignConnection) -> bool {
    let Some(expected) = foreign.root_world.upgrade() else { return false };
    if !Rc::ptr_eq(&expected, root) || foreign.instance_id.starts_with("local:") {
        return false;
    }
    let root_state = root.borrow();
    let actor_state = actor.borrow();
    let id = &*foreign.instance_id;
    root_state.nodes.is_live(id)
        && actor_state.nodes.is_live(id)
        && root_state.nodes.server_owned(id) == Some(true)
        && actor_state.nodes.server_owned(id) == Some(true)
        && root_state.nodes.class_name(id) == Some(foreign.instance_class.as_str())
        && actor_state.nodes.class_name(id) == Some(foreign.instance_class.as_str())
}

fn set_connection_enabled(lua: &Lua, ctx: &WorldRef, id: &str, name: &str, connection_id: u64, enabled: bool) -> Result<()> {
    let hub = app_hub(lua)?;
    let key_ref = SignalKeyRef(world_key(ctx), id, name);
    if let Some(record) = hub.borrow_mut().signals.get_mut(&key_ref).into_iter().flatten().find(|r| r.id == connection_id) { record.enabled = enabled; }
    Ok(())
}

fn set_foreign_enabled(lua: &Lua, foreign: &ForeignConnection, enabled: bool) -> Result<()> {
    let Some(root) = foreign.root_world.upgrade() else { return Ok(()) };
    let actor_id = foreign.actor_id.clone(); let generation = foreign.generation;
    let _ = super::actors::with_actor_generation_world(lua, &actor_id, generation, |actor_lua, actor_world| {
        if !foreign_world_matches(&root, actor_world, foreign) { return Ok(()); }
        set_connection_enabled(actor_lua, actor_world, &foreign.instance_id, &foreign.signal_name, foreign.connection_id, enabled)
    })?;
    Ok(())
}

fn set_enabled(lua: &Lua, this: &ConnectionHandle, enabled: bool) -> Result<()> {
    if let Some(foreign) = &this.foreign { return set_foreign_enabled(lua, foreign, enabled); }
    let Some(hub) = this.hub.upgrade() else { return Ok(()) };
    if let Some(record) = hub.borrow_mut().signals.get_mut(&this.key).into_iter().flatten().find(|r| r.id == this.id) { record.enabled = enabled; }
    Ok(())
}

fn fire_connection(lua: &Lua, this: &ConnectionHandle, args: MultiValue, defer: bool) -> Result<()> {
    if this.foreign.is_some() {
        return Err(mlua::Error::RuntimeError(
            "cannot Fire or Defer a connection owned by another Luau state".into(),
        ));
    }
    let Some(hub) = this.hub.upgrade() else {
        return Ok(());
    };
    let callback = {
        let mut state = hub.borrow_mut();
        let record = state
            .signals
            .get_mut(&this.key)
            .into_iter()
            .flatten()
            .find(|r| r.id == this.id);
        let Some(record) = record else {
            return Ok(());
        };
        if record.native || !record.connected || !record.enabled {
            return Ok(());
        }
        if record.waiter.is_some() {
            return Err(mlua::Error::RuntimeError(
                "a signal Wait connection cannot be fired directly".into(),
            ));
        }
        // Firing a :Once connection uses it up, as a real fire does (sUNC:
        // "Connection shouldn't exist after firing once").
        if record.once {
            record.connected = false;
        }
        record
            .callback
            .clone()
            .map(|callback| (callback, record.creator_thread.clone()))
    };
    if let Some((callback, creator_thread)) = callback {
        if defer {
            scheduler::enqueue_from(lua, callback, args, creator_thread.as_ref())?;
        } else {
            scheduler::callback_now_from(lua, callback, args, creator_thread.as_ref())?;
        }
    }
    Ok(())
}

fn disconnect(lua: &Lua, this: &ConnectionHandle) -> Result<()> {
    if let Some(foreign) = &this.foreign { return disconnect_foreign(lua, foreign); }
    if let Some(gate) = &this.gate {
        gate.set(false);
    }
    let Some(hub) = this.hub.upgrade() else { return Ok(()) };
    let mut state = hub.borrow_mut();
    let kref = key_ref(&this.key);
    let remove_key = if let Some(records) = state.signals.get_mut(&kref) {
        records.retain(|record| {
            if record.id != this.id {
                return true;
            }
            if let Some(gate) = &record.gate {
                gate.set(false);
            }
            false
        });
        maybe_shrink_records(records);
        records.is_empty()
    } else {
        false
    };
    if remove_key {
        state.signals.remove(&kref);
        state.maybe_shrink_signals();
    }
    Ok(())
}

fn disconnect_foreign(lua: &Lua, foreign: &ForeignConnection) -> Result<()> {
    let Some(root) = foreign.root_world.upgrade() else { return Ok(()) };
    let actor_id = foreign.actor_id.clone(); let generation = foreign.generation;
    let _ = super::actors::with_actor_generation_world(lua, &actor_id, generation, |actor_lua, actor_world| {
        if !foreign_world_matches(&root, actor_world, foreign) { return Ok(()); }
        let hub = app_hub(actor_lua)?;
        let mut state = hub.borrow_mut();
        let kref = SignalKeyRef(world_key(actor_world), &foreign.instance_id, &foreign.signal_name);
        let remove_key = if let Some(rows) = state.signals.get_mut(&kref) {
            rows.retain(|r| r.id != foreign.connection_id);
            maybe_shrink_records(rows);
            rows.is_empty()
        } else {
            false
        };
        if remove_key {
            state.signals.remove(&kref);
            state.maybe_shrink_signals();
        }
        Ok(())
    })?;
    Ok(())
}

/// Install the isolated hub. It only stores callbacks and delivers host-fired
/// events; it does not create Roblox globals, methods, or remote bindings.
pub fn install(lua: &Lua, _ctx: &WorldRef) -> Result<()> {
    if lua.app_data_ref::<SignalHubRef>().is_none() {
        lua.set_app_data(Rc::new(RefCell::new(SignalHub::new())));
    }
    let globals = lua.globals();
    let fire = lua.create_function(|lua, args: MultiValue| firesignal(lua, args))?;
    super::closures::mark_executor_closure(lua, &fire)?;
    super::closures::set_cname(lua, &fire, "firesignal")?;
    globals.set("firesignal", fire)?;
    let connections = lua.create_function(|lua, mut args: MultiValue| {
        let signal = args.pop_front().unwrap_or(Value::Nil);
        getconnections(lua, signal)
    })?;
    super::closures::mark_executor_closure(lua, &connections)?;
    super::closures::set_cname(lua, &connections, "getconnections")?;
    globals.set("getconnections", connections)?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn borrowed_key_hashes_match(world_id: usize, id: &str, name: &str) -> bool {
    use std::hash::BuildHasher;
    let state = RandomState::new();
    let owned: SignalKey = (world_id, Arc::from(id), Arc::from(name));
    let borrowed = SignalKeyRef(world_id, id, name);
    let closed_owned: ClosedKey = (world_id, Arc::from(id));
    let closed_borrowed = ClosedKeyRef(world_id, id);
    state.hash_one(&owned) == state.hash_one(&borrowed)
        && borrowed.equivalent(&owned)
        && state.hash_one(&closed_owned) == state.hash_one(&closed_borrowed)
        && closed_borrowed.equivalent(&closed_owned)
}
