//! Small physics view of the received scene. Does not retain a world snapshot.
use super::{owned_part_dynamics::Servo, physics_properties as received};
pub(crate) use crate::rust_host::geometry::{primitives_overlap, PosedPrimitive};
use rove_client_core::{
    physics::{received_rotation, OrientedBox, OrientedSurface},
    world::{ReadOnlyField, ReadOnlyNode, WorldView},
};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock},
};

fn constructors() -> &'static Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../runtime/owned-physics-constructors-745.json"
        ))
        .expect("pinned owned physics constructors")
    })
}

pub(crate) fn field(view: &WorldView, id: &str, name: &str) -> Option<Value> {
    if let Some(v) = view.get_property(id, name).or_else(|| match name {
        "Size" => view.get_property(id, "size"),
        "Shape" => view.get_property(id, "shape"),
        _ => None,
    }) {
        return Some(v);
    }
    if let Some(v) = received::property(view, id, name) {
        return Some(v);
    }
    if !received::constructor_known(view, id) {
        return None;
    }
    let class = view.class_name(id)?;
    // Non-scriptable constructor fields also used by the Python adapter.
    if class == "Part" && name == "Shape" {
        return Some(json!(1));
    }
    if class == "Workspace" && name == "TouchesUseCollisionGroups" {
        return Some(json!(false));
    }
    constructors()["classes"][class]["properties"][name]
        .get("value")
        .cloned()
}
fn vec3_ref(value: &Value) -> Option<[f64; 3]> {
    let values = value.get("$vector3").unwrap_or(value).as_array()?;
    if values.len() != 3 {
        return None;
    }
    let mut result = [0.; 3];
    for (output, value) in result.iter_mut().zip(values) {
        *output = value.as_f64().filter(|n| n.is_finite())?;
    }
    Some(result)
}

fn shared_node_id(view: &WorldView, id: &str) -> Arc<str> {
    view.read_only_node(id)
        .map(|n| n.shared_id())
        .unwrap_or_else(|| Arc::from(id))
}

fn workspace_within(view: &WorldView, id: &str, hops: usize) -> Option<Arc<str>> {
    if hops == 0 {
        return None;
    }
    if view.class_name(id) == Some("Workspace") {
        return view.read_only_node(id).map(|n| n.shared_id());
    }
    let mut cursor = view.parent(id)?;
    for _ in 1..hops {
        if view.class_name(cursor) == Some("Workspace") {
            return view.read_only_node(cursor).map(|n| n.shared_id());
        }
        cursor = view.parent(cursor)?;
    }
    None
}

pub(crate) fn workspace(view: &WorldView, id: &str) -> Option<Arc<str>> {
    workspace_within(view, id, 256)
}

fn node_workspace(view: &WorldView, node: &ReadOnlyNode) -> Option<Arc<str>> {
    if node.class_name() == "Workspace" {
        return Some(node.shared_id());
    }
    let ReadOnlyField::Value(parent) = node.parent() else {
        return None;
    };
    workspace_within(view, parent, 255)
}

fn size_node(view: &WorldView, node: &ReadOnlyNode) -> Option<[f64; 3]> {
    let raw = if let Some(v) = node.property("Size").or_else(|| node.property("size")) {
        vec3_ref(&v)
    } else if node.class_name() == "Part" && received::constructor_known(view, node.id()) {
        constructors()["classes"]["Part"]["properties"]["Size"]
            .get("value")
            .and_then(vec3_ref)
    } else {
        received::vector(received::property(view, node.id(), "Size"))
    };
    raw.filter(|v| v.iter().all(|v| *v > 0. && *v < 1e9))
}

pub(crate) fn size(view: &WorldView, id: &str) -> Option<[f64; 3]> {
    let node = view.read_only_node(id)?;
    size_node(view, &node)
}

fn is_box_node(view: &WorldView, node: &ReadOnlyNode) -> bool {
    if node.class_name() != "Part" {
        return false;
    }
    match node.property("Shape").or_else(|| node.property("shape")) {
        Some(v) => v.as_i64() == Some(1),
        None => received::constructor_known(view, node.id()),
    }
}

pub(crate) fn is_box(view: &WorldView, id: &str) -> bool {
    view.read_only_node(id)
        .is_some_and(|node| is_box_node(view, &node))
}

/// The solid a BasePart touches with, as Enum.PartType numbers (Ball 0,
/// Block 1, Cylinder 2, Wedge 3, CornerWedge 4). MeshPart, UnionOperation and
/// every other class use the oriented box of Size: Rove has no collision-
/// fidelity hulls (an approximation; Roblox uses the part's CollisionFidelity).
/// A Part whose Shape was never received is a Block only when its creation
/// was complete (the constructor default).
pub(crate) fn touch_shape(view: &WorldView, id: &str) -> Option<i64> {
    let node = view.read_only_node(id)?;
    touch_shape_node(view, &node)
}

fn touch_shape_node(view: &WorldView, node: &ReadOnlyNode) -> Option<i64> {
    match node.class_name() {
        "WedgePart" => Some(3),
        "CornerWedgePart" => Some(4),
        "Part" => match node.property("Shape").or_else(|| node.property("shape")) {
            Some(v) => v.as_i64().filter(|v| (0..=4).contains(v)),
            None => received::constructor_known(view, node.id()).then_some(1),
        },
        _ => Some(1),
    }
}

fn node_bounds(view: &WorldView, node: &ReadOnlyNode) -> Option<OrientedBox> {
    // The same precedence scripts see (engine_world_projection): ReplicationPV
    // wins only when strictly newer than CFrame, and a missing revision counts
    // as the creation sequence. Preferring ReplicationPV on a tie put a touch
    // listener at a stale pose (the sUNC game's CP9 trigger sat at the origin
    // in some sessions, so its touch was never detected).
    let created = node.created_sequence().unwrap_or(0);
    let revision = |key| {
        node.metadata_field("property_revisions", key)
            .and_then(|v| v.as_u64())
            .unwrap_or(created)
    };
    let keys = if revision("ReplicationPV") > revision("CFrame") {
        ["ReplicationPV", "CFrame"]
    } else {
        ["CFrame", "ReplicationPV"]
    };
    let (value, pos) = keys.into_iter().find_map(|key| {
        let value = node.property(key)?;
        let frame = value.get("$cframe").unwrap_or(&value);
        let pos = vec3_ref(frame.get("position")?)?;
        Some((value, pos))
    })?;
    let frame = value.get("$cframe").unwrap_or(&value);
    OrientedBox::new(
        pos,
        size_node(view, node)?.map(|v| v / 2.),
        received_rotation(frame)?,
    )
    .ok()
}

fn bounds(view: &WorldView, id: &str) -> Option<OrientedBox> {
    let node = view.read_only_node(id)?;
    node_bounds(view, &node)
}

fn default_group_node(view: &WorldView, node: &ReadOnlyNode) -> bool {
    if let Some(v) = node.property("CollisionGroup") {
        return bytes(&v).is_some_and(|v| v.as_ref() == b"Default");
    }
    if let Some(v) = node.property("CollisionGroupReplicate") {
        return bytes(&v).is_some_and(|v| v.len() == 1 || (v.len() > 1 && &v[1..] == b"Default"));
    }
    if let Some(v) = node.property("CollisionGroupId") {
        return v.as_i64() == Some(0);
    }
    received::constructor_known(view, node.id())
}

pub(crate) fn default_group(view: &WorldView, id: &str) -> bool {
    view.read_only_node(id)
        .is_some_and(|node| default_group_node(view, &node))
}

fn bytes(v: &Value) -> Option<Cow<'_, [u8]>> {
    if let Some(s) = v.as_str().filter(|s| s.len() <= 4096) {
        return Some(Cow::Borrowed(s.as_bytes()));
    }
    let s = v
        .get("$bytes_hex")?
        .as_str()
        .filter(|s| s.len() <= 8192 && s.len() % 2 == 0)?;
    let mut decoded = Vec::with_capacity(s.len() / 2);
    for c in s.as_bytes().chunks_exact(2) {
        decoded.push(((c[0] as char).to_digit(16)? * 16 + (c[1] as char).to_digit(16)?) as u8);
    }
    Some(Cow::Owned(decoded))
}

fn validate_collision_rows(rows: &[(u8, &str, u32)]) -> Option<bool> {
    if rows.is_empty() || rows.len() > 32 {
        return None;
    }
    let mut seen_ids = 0u32;
    let mut names = HashSet::with_capacity(rows.len());
    let mut result = None;
    for &(id, name, mask) in rows {
        if id >= 32
            || name.is_empty()
            || name.len() > 100
            || name.contains('\0')
            || (seen_ids & (1u32 << id)) != 0
            || !names.insert(name)
            || (id == 0) != (name == "Default")
        {
            return None;
        }
        seen_ids |= 1u32 << id;
        if id == 0 {
            result = Some(mask & 1 != 0);
        }
    }
    result
}

// The isolated model currently handles Default against Default. Respect its
// actual mask; unfamiliar groups remain unsupported instead of assuming yes.
/// Whether the Default collision group collides with itself in `root`.
pub(crate) fn default_collides(view: &WorldView, root: &str) -> Option<bool> {
    default_collidable(view, root, None)
}
fn default_collidable(view: &WorldView, root: &str, service: Option<&str>) -> Option<bool> {
    if let Some(v) = view.get_property(root, "CollisionGroupData") {
        let raw = bytes(&v)?;
        if raw.is_empty() {
            return Some(true);
        }
        if raw.len() < 2 || raw[0] != 1 || !(1..=32).contains(&raw[1]) {
            return None;
        }
        let count = raw[1] as usize;
        let mut rows = Vec::with_capacity(count);
        let mut at = 2;
        for _ in 0..count {
            let header = raw.get(at..at + 7)?;
            if header[1] != 4 {
                return None;
            }
            let (id, mask, len) = (
                header[0],
                u32::from_le_bytes(header[2..6].try_into().ok()?),
                header[6] as usize,
            );
            at += 7;
            let name = std::str::from_utf8(raw.get(at..at + len)?).ok()?;
            at += len;
            rows.push((id, name, mask));
        }
        if at != raw.len() {
            return None;
        }
        return validate_collision_rows(&rows);
    }
    if let Some(v) = view
        .get_property(root, "CollisionGroups")
        .or_else(|| service.and_then(|id| view.get_property(id, "CollisionGroups")))
    {
        let raw = bytes(&v)?;
        let text = std::str::from_utf8(&raw).ok()?;
        if text.is_empty() {
            return Some(true);
        }
        let mut rows = Vec::new();
        for row in text.split('\\') {
            let mut parts = row.split('^');
            let (Some(f0), Some(f1), Some(f2), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return None;
            };
            let mask = f2.parse::<i64>().ok()?;
            if !(-(1_i64 << 31)..(1_i64 << 32)).contains(&mask) {
                return None;
            }
            rows.push((f1.parse::<u8>().ok()?, f0, mask as u32));
            if rows.len() > 32 {
                return None;
            }
        }
        return validate_collision_rows(&rows);
    }
    received::constructor_known(view, root).then_some(true)
}
fn isa<'a>(mut class: &'a str, target: &str, parents: &'a HashMap<String, String>) -> bool {
    for _ in 0..128 {
        if class == target {
            return true;
        }
        let Some(p) = parents.get(class) else {
            return false;
        };
        class = p;
    }
    false
}
pub(crate) struct Item {
    pub id: String,
    pub workspace: Arc<str>,
    pub bounds: Option<OrientedBox>,
    pub supported: bool,
    pub anchored: bool,
    /// The touch solid (`touch_shape`); listeners only.
    pub shape: Option<i64>,
}
impl Item {
    /// Whether `source` shares volume with this listener's real solid.
    pub fn overlaps(&self, source: &PosedPrimitive) -> bool {
        let (Some(bounds), Some(shape)) = (self.bounds, self.shape) else {
            return false;
        };
        let target = PosedPrimitive {
            position: bounds.center,
            rotation: bounds.rotation,
            size: bounds.half_size.map(|v| v * 2.),
            shape,
        };
        primitives_overlap(source, &target) == Some(true)
    }
}

/// The listener `Item` for `id` (a part with a TouchTransmitter), when it can
/// be touched: an anchored BasePart in a Workspace with CanTouch true. Same
/// admission as `Scene::build`.
fn listener_item(view: &WorldView, parents: &HashMap<String, String>, id: &str) -> Option<Item> {
    let node = view.read_only_node(id)?;
    if !isa(node.class_name(), "BasePart", parents)
        || field(view, id, "Anchored") != Some(json!(true))
        || field(view, id, "CanTouch") != Some(json!(true))
    {
        return None;
    }
    let shape = touch_shape_node(view, &node);
    Some(Item {
        id: id.into(),
        workspace: node_workspace(view, &node)?,
        bounds: node_bounds(view, &node),
        supported: shape.is_some(),
        anchored: true,
        shape,
    })
}

const INDEX_PENDING_LIMIT: usize = 16384;
const INDEX_REFRESH_SECONDS: f64 = 1.0;

/// Touch listeners kept up to date from replication instead of world scans:
/// one scan for TouchTransmitters, then the created ids of each receipt.
/// A full `Scene::build` scans the world twice (tens of ms in MM2) and
/// creations arrive nearly every tick in busy places.
#[derive(Default)]
pub(crate) struct ListenerIndex {
    scanned: bool,
    /// TouchTransmitter id -> the part (if any) it currently listens on.
    transmitters: HashMap<Arc<str>, Option<Arc<str>>>,
    created: Vec<String>,
    /// Ids whose touch-relevant fields changed since the items were built.
    changed: bool,
    items: Vec<Item>,
    listener_ids: HashSet<Arc<str>>,
    ancestor_ids: HashSet<Arc<str>>,
    built_at: Option<f64>,
    pub scans: u64,
    pub builds: u64,
}

impl ListenerIndex {
    pub fn observe(&mut self, rows: &[Value]) {
        for action in rows {
            match action["kind"].as_str() {
                Some("create") => {
                    let id = action["node"]["id"].as_str().or_else(|| action["id"].as_str());
                    match id {
                        Some(id) if self.created.len() < INDEX_PENDING_LIMIT => {
                            self.created.push(id.to_owned())
                        }
                        _ => self.scanned = false,
                    }
                }
                Some("remove" | "destroy") => {
                    if let Some(id) = action["id"].as_str() {
                        self.changed |= self.transmitters.contains_key(id)
                            || self.listener_ids.contains(id)
                            || self.ancestor_ids.contains(id);
                    }
                }
                _ => {
                    let Some(id) = action["id"].as_str() else { continue };
                    let is_tracked =
                        self.transmitters.contains_key(id) || self.listener_ids.contains(id);
                    let is_ancestor = self.ancestor_ids.contains(id);
                    if !is_tracked && !is_ancestor {
                        continue;
                    }
                    if let Some(fields) = action["fields"].as_object() {
                        if is_tracked {
                            self.changed |= fields.keys().any(|k| {
                                matches!(
                                    k.as_str(),
                                    "Parent"
                                        | "Anchored"
                                        | "CanTouch"
                                        | "Size"
                                        | "size"
                                        | "Shape"
                                        | "shape"
                                        | "CFrame"
                                        | "ReplicationPV"
                                )
                            });
                        } else {
                            self.changed |= fields.contains_key("Parent");
                        }
                    } else {
                        self.changed = true;
                    }
                }
            }
        }
    }

    /// The current listeners. Rebuilt when one was created, changed or
    /// removed, and at least every INDEX_REFRESH_SECONDS.
    pub fn listeners(
        &mut self,
        view: &WorldView,
        parents: &HashMap<String, String>,
        now: f64,
    ) -> &[Item] {
        let mut dirty = self.changed;
        let transmitter_parent = |n: &ReadOnlyNode| match n.parent() {
            ReadOnlyField::Value(p) => Some(shared_node_id(view, p)),
            _ => None,
        };
        if !self.scanned {
            self.transmitters.clear();
            view.for_each_node(|n| {
                if n.class_name() == "TouchTransmitter" {
                    self.transmitters
                        .insert(n.shared_id(), transmitter_parent(&n));
                }
            });
            self.created.clear();
            self.scanned = true;
            self.scans += 1;
            dirty = true;
        }
        for id in std::mem::take(&mut self.created) {
            if self.listener_ids.contains(id.as_str()) || self.ancestor_ids.contains(id.as_str()) {
                dirty = true;
            }
            if let Some(n) = view
                .read_only_node(&id)
                .filter(|n| n.class_name() == "TouchTransmitter")
            {
                self.transmitters
                    .insert(n.shared_id(), transmitter_parent(&n));
                dirty = true;
            }
        }
        if dirty || self.built_at.is_none_or(|t| !(now - t < INDEX_REFRESH_SECONDS)) {
            // Transmitters that left or moved follow the current world.
            self.transmitters
                .retain(|t, _| view.class_name(t) == Some("TouchTransmitter"));
            for (t, p) in self.transmitters.iter_mut() {
                let current = view.parent(t);
                if p.as_deref() != current {
                    *p = current.map(|parent| shared_node_id(view, parent));
                }
            }
            self.listener_ids = self.transmitters.values().flatten().cloned().collect();
            self.ancestor_ids.clear();
            for id in &self.listener_ids {
                let mut cursor = view.parent(id);
                for _ in 0..256 {
                    let Some(parent) = cursor else { break };
                    if view.class_name(parent) == Some("DataModel") {
                        break;
                    }
                    if !self.ancestor_ids.insert(shared_node_id(view, parent)) {
                        break;
                    }
                    cursor = view.parent(parent);
                }
            }
            self.items = self
                .listener_ids
                .iter()
                .filter_map(|id| listener_item(view, parents, id))
                .collect();
            self.items.sort_by(|a, b| a.id.cmp(&b.id));
            self.transmitters.shrink_to(self.transmitters.len() * 2);
            self.ancestor_ids.shrink_to(self.ancestor_ids.len() * 2);
            self.changed = false;
            self.built_at = Some(now);
            self.builds += 1;
        }
        &self.items
    }
}

#[derive(Default)]
pub(crate) struct Scene {
    pub colliders: Vec<Item>,
    pub listeners: Vec<Item>,
    pub forces: HashMap<Arc<str>, Vec<Arc<str>>>,
    pub unsupported_forces: HashSet<Arc<str>>,
    pub overflow: bool,
    default_masks: HashMap<Arc<str>, Option<bool>>,
}
impl Scene {
    // Pose receipts do not change membership or collision policy. Refresh the
    // existing entries from this revision instead of rescanning the world.
    pub fn refresh_poses(&mut self, view: &WorldView, changed: &HashSet<String>) {
        for item in self.colliders.iter_mut().chain(self.listeners.iter_mut()) {
            if changed.contains(&item.id) {
                item.bounds = bounds(view, &item.id);
            }
        }
    }

    /// Re-read every touch listener's box when there are few of them, so a
    /// pose that reached the world by a route the change tracking didn't see
    /// can't leave a listener stale.
    pub fn refresh_listener_bounds(&mut self, view: &WorldView) {
        if self.listeners.len() <= 256 {
            for item in self.listeners.iter_mut() {
                item.bounds = bounds(view, &item.id);
            }
        }
    }

    pub fn build(view: &WorldView, parents: &HashMap<String, String>) -> Self {
        let mut out = Self::default();
        let mut listeners = HashSet::new();
        let mut service: Option<Arc<str>> = None;
        let mut roots = Vec::new();
        view.for_each_node(|n| {
            if n.class_name() == "PhysicsService" {
                service = Some(n.shared_id());
            }
            if n.class_name() == "Workspace" {
                roots.push(n.shared_id());
            }
            if n.class_name() == "NoCollisionConstraint"
                && n.property("Enabled") != Some(json!(false))
            {
                for key in ["Part0", "Part1"] {
                    if let Some(v) = n.property(key) {
                        if let Some(id) = v.get("$ref").and_then(Value::as_str) {
                            out.unsupported_forces.insert(shared_node_id(view, id));
                        }
                    }
                }
            }
            if n.class_name() == "TouchTransmitter" {
                if let ReadOnlyField::Value(p) = n.parent() {
                    listeners.insert(shared_node_id(view, p));
                }
            }
            if isa(n.class_name(), "BodyMover", parents)
                || isa(n.class_name(), "Constraint", parents)
            {
                if let ReadOnlyField::Value(p) = n.parent() {
                    let parent_id = shared_node_id(view, p);
                    if n.class_name() == "BodyVelocity" {
                        out.forces.entry(parent_id).or_default().push(n.shared_id());
                    } else {
                        out.unsupported_forces.insert(parent_id);
                    }
                }
            }
        });
        for root in roots {
            let collidable = default_collidable(view, &root, service.as_deref());
            out.default_masks.insert(root, collidable);
        }
        if listeners.len() > 4096 {
            out.overflow = true;
            out.forces.shrink_to_fit();
            out.unsupported_forces.shrink_to_fit();
            out.default_masks.shrink_to_fit();
            return out;
        }
        view.for_each_node(|n| {
            if !isa(n.class_name(), "BasePart", parents) {
                return;
            }
            let Some(root) = node_workspace(view, &n) else {
                return;
            };
            let anchored = field(view, n.id(), "Anchored") == Some(json!(true));
            let bounds = node_bounds(view, &n);
            let supported = is_box_node(view, &n);
            if listeners.contains(n.id())
                && anchored
                && field(view, n.id(), "CanTouch") == Some(json!(true))
            {
                // Any primitive or box-approximated solid can be touched.
                let shape = touch_shape_node(view, &n);
                out.listeners.push(Item {
                    id: n.id().into(),
                    workspace: Arc::clone(&root),
                    bounds,
                    supported: shape.is_some(),
                    anchored,
                    shape,
                });
            }
            if field(view, n.id(), "CanCollide") == Some(json!(true)) {
                if out.colliders.len() >= 65536 {
                    out.overflow = true;
                    return;
                }
                out.colliders.push(Item {
                    id: n.id().into(),
                    workspace: root,
                    bounds,
                    supported: supported && default_group_node(view, &n),
                    anchored,
                    shape: None,
                });
            }
        });
        out.colliders.shrink_to_fit();
        out.listeners.shrink_to_fit();
        for list in out.forces.values_mut() {
            list.shrink_to_fit();
        }
        out.forces.shrink_to_fit();
        out.unsupported_forces.shrink_to_fit();
        out.default_masks.shrink_to_fit();
        out
    }
    pub fn motion_geometry(
        &self,
        view: &WorldView,
        id: &str,
        root: &str,
        p: [f64; 3],
        v: [f64; 3],
        size: [f64; 3],
        dt: f64,
        gravity: f64,
    ) -> Result<Vec<OrientedSurface>, &'static str> {
        if self.overflow {
            return Err("scene_geometry_budget");
        }
        if field(view, id, "CanCollide") == Some(json!(false)) {
            return Ok(Vec::new());
        }
        if !default_group(view, id) {
            return Err("collision_group_unsupported");
        }
        let defaults_collide = self
            .default_masks
            .get(root)
            .copied()
            .flatten()
            .ok_or("collision_matrix_unavailable")?;
        let radius = size.into_iter().fold(0., f64::max) * 0.5
            + size.into_iter().fold(f64::INFINITY, f64::min).max(1.);
        let end = std::array::from_fn::<_, 3, _>(|i| {
            p[i] + v[i] * dt - if i == 1 { 0.5 * gravity * dt * dt } else { 0. }
        });
        let mut output = Vec::new();
        for item in &self.colliders {
            if item.id == id || item.workspace.as_ref() != root {
                continue;
            }
            let b = item.bounds.ok_or("collision_geometry_unavailable")?;
            let extent: [f64; 3] = std::array::from_fn(|i| {
                (0..3)
                    .map(|j| b.rotation[i * 3 + j].abs() * b.half_size[j])
                    .sum()
            });
            if (0..3).any(|i| {
                b.center[i] + extent[i] < p[i].min(end[i]) - radius
                    || b.center[i] - extent[i] > p[i].max(end[i]) + radius
            }) {
                continue;
            }
            if !item.anchored || !item.supported {
                return Err("nearby_collision_geometry_unsupported");
            }
            if !defaults_collide {
                continue;
            }
            output.push(OrientedSurface {
                node_id: item.id.clone(),
                bounds: b,
            });
        }
        Ok(output)
    }
    pub fn servo(
        &self,
        view: &WorldView,
        id: &str,
        size: [f64; 3],
    ) -> Result<Option<Servo>, &'static str> {
        if self.unsupported_forces.contains(id) {
            return Err("force_class_unsupported");
        }
        let Some(forces) = self.forces.get(id) else {
            return Ok(None);
        };
        if forces.len() != 1 {
            return Err("multiple_velocity_servos_unsupported");
        }
        let force = &forces[0];
        let scalar = |name| {
            field(view, force, name)
                .and_then(|v| v.as_f64())
                .ok_or("velocity_servo_property_unavailable")
        };
        let vector_prop = |name| -> Result<[f64; 3], &'static str> {
            if let Some(v) = view.get_property(force, name) {
                return vec3_ref(&v).ok_or("velocity_servo_property_unavailable");
            }
            if !received::constructor_known(view, force) {
                return Err("velocity_servo_property_unavailable");
            }
            let class = view
                .class_name(force)
                .ok_or("velocity_servo_property_unavailable")?;
            constructors()["classes"][class]["properties"][name]
                .get("value")
                .and_then(vec3_ref)
                .ok_or("velocity_servo_property_unavailable")
        };
        let target = vector_prop("Velocity")?;
        let max_force = vector_prop("MaxForce")?;
        // Same mass admission as Python: a received mass, or a complete
        // default-material block's measured constructor mass scaled by volume.
        let mass = if let Some(mass) = view
            .get_property(id, "Mass")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && *v > 0.)
        {
            mass
        } else {
            if !received::constructor_known(view, id)
                || view.get_property(id, "Material").is_some()
                || view.get_property(id, "MaterialVariant").is_some()
                || field(view, id, "CustomPhysicalProperties") != Some(Value::Null)
            {
                return Err("body_velocity_mass_unavailable");
            }
            let p = &constructors()["classes"]["Part"]["properties"];
            let mass = p["Mass"]["value"]
                .as_f64()
                .ok_or("constructor_mass_unavailable")?;
            let dimensions =
                vec3_ref(&p["Size"]["value"]).ok_or("constructor_mass_unavailable")?;
            mass * size.into_iter().product::<f64>() / dimensions.into_iter().product::<f64>()
        };
        Ok(Some(Servo {
            target,
            max_force,
            gain: scalar("P")?,
            mass,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_client_core::world::WorldStore;
    #[test]
    fn owned_scene_constructor_subset_matches_its_pinned_source() {
        let source: Value =
            serde_json::from_str(include_str!("../../runtime/class-constructors-745.json"))
                .unwrap();
        for (class, entry) in constructors()["classes"].as_object().unwrap() {
            for (name, property) in entry["properties"].as_object().unwrap() {
                assert_eq!(property, &source["classes"][class]["properties"][name]);
            }
        }
    }
    #[test]
    fn owned_scene_default_collision_mask_is_received_not_assumed() {
        for (property, value, expected) in [
            ("CollisionGroups", json!("Default^0^-1"), Some(true)),
            ("CollisionGroups", json!("Default^0^0"), Some(false)),
            ("CollisionGroups", json!("Unknown^0^-1"), None),
            (
                "CollisionGroupData",
                json!({"$bytes_hex":"01010004000000000744656661756c74"}),
                Some(false),
            ),
            (
                "CollisionGroupData",
                json!({"$bytes_hex":"01010004ffffffff0744656661756c74"}),
                Some(true),
            ),
            ("CollisionGroupData", json!({"$bytes_hex":"01010004"}), None),
        ] {
            let store = WorldStore::from_snapshot(&json!({"version":1,"nodes":[
                {"id":"root","class_name":"Workspace","properties":{property:value}}
            ]}))
            .unwrap();
            assert_eq!(
                default_collidable(&store.view(), "root", None),
                expected,
                "{property}: {value}"
            );
        }
    }
    #[test]
    fn owned_scene_defaults_require_a_complete_creation_and_keep_aliases() {
        let store=WorldStore::from_snapshot(&json!({"version":1,"nodes":[
            {"id":"partial","class_name":"Part","properties":{}},
            {"id":"full","class_name":"Part","received_creation_complete":true,"properties":{"size":[8,2,4],"CanTouch":false}}
        ]})).unwrap();
        let view = store.view();
        assert_eq!(field(&view, "partial", "CanTouch"), None);
        assert_eq!(field(&view, "full", "CanTouch"), Some(json!(false)));
        assert_eq!(field(&view, "full", "Shape"), Some(json!(1)));
        assert_eq!(size(&view, "full"), Some([8., 2., 4.]));
    }

    #[test]
    fn scene_shares_world_ids_and_shrinks_retained_capacities() {
        let mut nodes = vec![
            json!({"id":"workspace","class_name":"Workspace","received_creation_complete":true,"properties":{}}),
            json!({"id":"1:5","class_name":"Part","parent":"workspace","received_creation_complete":true,
                "properties":{"Anchored":false,"CanCollide":true}}),
            json!({"id":"1:6","class_name":"BodyVelocity","parent":"1:5","received_creation_complete":true,"properties":{}}),
        ];
        for i in 10..45 {
            nodes.push(json!({"id":format!("1:{i}"),"class_name":"Part","parent":"workspace","received_creation_complete":true,
                "properties":{"Anchored":true,"CanCollide":true,"CanTouch":true,
                "CFrame":{"$cframe":{"position":[i as f64 * 4.,0.,0.],"rotation":[1.,0.,0.,0.,1.,0.,0.,0.,1.]}}}}));
            nodes.push(json!({"id":format!("2:{i}"),"class_name":"TouchTransmitter","parent":format!("1:{i}"),"properties":{}}));
        }
        let store = WorldStore::from_snapshot(&json!({"version":1,"nodes":nodes})).unwrap();
        let view = store.view();
        let parents = HashMap::from([
            ("Part".into(), "BasePart".into()),
            ("BodyVelocity".into(), "BodyMover".into()),
        ]);
        let scene = Scene::build(&view, &parents);
        let ws_arc = view.read_only_node("workspace").unwrap().shared_id();
        for item in scene.colliders.iter().chain(&scene.listeners) {
            assert!(Arc::ptr_eq(&item.workspace, &ws_arc));
        }
        let part_arc = view.read_only_node("1:5").unwrap().shared_id();
        let force_arc = view.read_only_node("1:6").unwrap().shared_id();
        let (key, forces) = scene.forces.iter().next().unwrap();
        assert!(Arc::ptr_eq(key, &part_arc));
        assert!(Arc::ptr_eq(&forces[0], &force_arc));
        assert_eq!(scene.colliders.capacity(), scene.colliders.len());
        assert_eq!(scene.listeners.capacity(), scene.listeners.len());
        let servo = scene.servo(&view, "1:5", [4., 1.2, 2.]).unwrap().unwrap();
        assert_eq!(servo.target, [0., 2., 0.]);
        assert_eq!(servo.max_force, [4000., 4000., 4000.]);
    }

    #[test]
    fn non_part_baseparts_default_cantouch_true_and_respect_explicit_false() {
        let store = WorldStore::from_snapshot(&json!({"version":1,"sequence":1,"nodes":[
            {"id":"ws","class_name":"Workspace","received_creation_complete":true,"properties":{}},
            {"id":"1:10","class_name":"MeshPart","parent":"ws","received_creation_complete":true,
             "properties":{"Anchored":true,"Size":{"$vector3":[2,2,2]},
                "CFrame":{"$cframe":{"position":[0,0,0],"rotation":[1,0,0,0,1,0,0,0,1]}}}},
            {"id":"2:10","class_name":"TouchTransmitter","parent":"1:10","properties":{}},
            {"id":"1:11","class_name":"UnionOperation","parent":"ws","received_creation_complete":true,
             "properties":{"Anchored":true,"Size":{"$vector3":[2,2,2]},
                "CFrame":{"$cframe":{"position":[5,0,0],"rotation":[1,0,0,0,1,0,0,0,1]}}}},
            {"id":"2:11","class_name":"TouchTransmitter","parent":"1:11","properties":{}},
            {"id":"1:12","class_name":"WedgePart","parent":"ws","received_creation_complete":true,
             "properties":{"Anchored":true,"CanTouch":false,"Size":{"$vector3":[2,2,2]},
                "CFrame":{"$cframe":{"position":[10,0,0],"rotation":[1,0,0,0,1,0,0,0,1]}}}},
            {"id":"2:12","class_name":"TouchTransmitter","parent":"1:12","properties":{}},
            {"id":"1:13","class_name":"MeshPart","parent":"ws",
             "properties":{"Anchored":true,"Size":{"$vector3":[2,2,2]},
                "CFrame":{"$cframe":{"position":[15,0,0],"rotation":[1,0,0,0,1,0,0,0,1]}}}},
            {"id":"2:13","class_name":"TouchTransmitter","parent":"1:13","properties":{}}
        ]}))
        .unwrap();
        let view = store.view();
        let parents = HashMap::from([
            ("MeshPart".into(), "BasePart".into()),
            ("UnionOperation".into(), "BasePart".into()),
            ("WedgePart".into(), "BasePart".into()),
        ]);
        assert_eq!(field(&view, "1:10", "CanTouch"), Some(json!(true)));
        assert_eq!(field(&view, "1:11", "CanTouch"), Some(json!(true)));
        assert_eq!(field(&view, "1:12", "CanTouch"), Some(json!(false)));
        assert_eq!(field(&view, "1:13", "CanTouch"), None);

        let mut index = ListenerIndex::default();
        let ids: Vec<_> = index
            .listeners(&view, &parents, 1.0)
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(ids, ["1:10", "1:11"]);

        let scene = Scene::build(&view, &parents);
        let mut scene_ids: Vec<_> = scene.listeners.iter().map(|i| i.id.as_str()).collect();
        scene_ids.sort();
        assert_eq!(scene_ids, ["1:10", "1:11"]);
    }

    #[test]
    fn listener_index_tracks_late_parented_transmitters_and_model_reparenting() {
        let mut store = WorldStore::from_snapshot(&json!({"version":1,"sequence":1,"nodes":[
            {"id":"game","class_name":"DataModel","properties":{}},
            {"id":"ws","class_name":"Workspace","parent":"game","received_creation_complete":true,"properties":{}},
            {"id":"rs","class_name":"ReplicatedStorage","parent":"game","properties":{}},
            {"id":"1:5","class_name":"Model","parent":"rs","properties":{}},
            {"id":"1:6","class_name":"Part","parent":"1:5","received_creation_complete":true,
             "properties":{"Anchored":true,"Size":{"$vector3":[2,2,2]},
                "CFrame":{"$cframe":{"position":[0,0,0],"rotation":[1,0,0,0,1,0,0,0,1]}}}},
            {"id":"1:7","class_name":"Part","parent":"ws","received_creation_complete":true,
             "properties":{"Anchored":true,"Size":{"$vector3":[2,2,2]},
                "CFrame":{"$cframe":{"position":[4,0,0],"rotation":[1,0,0,0,1,0,0,0,1]}}}}
        ]}))
        .unwrap();
        let parents = HashMap::from([("Part".into(), "BasePart".into())]);
        let mut index = ListenerIndex::default();
        // Initial scan at t=1.0: no TouchTransmitters yet.
        assert!(index.listeners(&store.view(), &parents, 1.0).is_empty());

        // 1. TouchTransmitter created with Parent = null, then later reparented to 1:7.
        let r1 = vec![json!({"kind":"create","sequence":2,"node":{
            "id":"2:1","class_name":"TouchTransmitter","properties":{}}})];
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":2,"actions":r1}))
            .unwrap();
        index.observe(&r1);
        assert!(index.listeners(&store.view(), &parents, 1.05).is_empty());

        let r2 = vec![json!({"kind":"set","sequence":3,"id":"2:1","fields":{"Parent":{"$ref":"1:7"}}})];
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":3,"actions":r2}))
            .unwrap();
        index.observe(&r2);
        let ids: Vec<_> = index
            .listeners(&store.view(), &parents, 1.10)
            .iter()
            .map(|i| i.id.clone())
            .collect();
        assert_eq!(ids, ["1:7"]);

        // 2. TouchTransmitter inside Model in ReplicatedStorage -> Model reparented into Workspace.
        let r3 = vec![json!({"kind":"create","sequence":4,"node":{
            "id":"2:2","class_name":"TouchTransmitter","parent":"1:6","properties":{}}})];
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":4,"actions":r3}))
            .unwrap();
        index.observe(&r3);
        let ids: Vec<_> = index
            .listeners(&store.view(), &parents, 1.15)
            .iter()
            .map(|i| i.id.clone())
            .collect();
        assert_eq!(ids, ["1:7"]);

        let r4 = vec![json!({"kind":"set","sequence":5,"id":"1:5","fields":{"Parent":{"$ref":"ws"}}})];
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":5,"actions":r4}))
            .unwrap();
        index.observe(&r4);
        let ids: Vec<_> = index
            .listeners(&store.view(), &parents, 1.20)
            .iter()
            .map(|i| i.id.clone())
            .collect();
        assert_eq!(ids, ["1:6", "1:7"]);

        // 3. Model reparented back out of Workspace -> disappears immediately before 1s refresh.
        let r5 = vec![json!({"kind":"set","sequence":6,"id":"1:5","fields":{"Parent":{"$ref":"rs"}}})];
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":6,"actions":r5}))
            .unwrap();
        index.observe(&r5);
        let ids: Vec<_> = index
            .listeners(&store.view(), &parents, 1.25)
            .iter()
            .map(|i| i.id.clone())
            .collect();
        assert_eq!(ids, ["1:7"]);
    }
}
