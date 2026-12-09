//! Touch sources for the own character: every BasePart joined to the
//! predicted root, posed through its joints.
//!
//! A real client reports touches between the parts it simulates (its own
//! character's limbs) and parts with touch listeners; the server then fires
//! `Touched`. Limbs follow the root through their joints:
//! `Part1 = Part0 * C0 * C1:Inverse()` for JointInstances (Motor6D, Weld, ...)
//! and the received relative pose for WeldConstraints. Motor6D.Transform
//! (animation) is not replicated and is left out: limbs are in their rest pose.
use crate::owned_part_scene::{self as scene, PosedPrimitive};
use rove_client_core::{
    physics::received_rotation,
    world::{ReadOnlyNode, WorldView},
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// Characters larger than this are not posed (bounded work per tick).
const MAX_DESCENDANTS: usize = 1024;
const MAX_PARTS: usize = 128;

#[derive(Clone, Debug)]
pub(crate) struct CharacterPart {
    pub id: String,
    pub generation: u64,
    pub pose: PosedPrimitive,
}

type Frame = ([f64; 3], [f64; 9]);

fn mul(a: &Frame, b: &Frame) -> Frame {
    let (p, r) = a;
    let rot = std::array::from_fn(|i| {
        let (row, col) = (i / 3, i % 3);
        (0..3).map(|k| r[row * 3 + k] * b.1[k * 3 + col]).sum()
    });
    let pos = std::array::from_fn(|i| p[i] + (0..3).map(|k| r[i * 3 + k] * b.0[k]).sum::<f64>());
    (pos, rot)
}

fn inverse(a: &Frame) -> Frame {
    let r = &a.1;
    let rt = [r[0], r[3], r[6], r[1], r[4], r[7], r[2], r[5], r[8]];
    let pos = std::array::from_fn(|i| -(0..3).map(|k| rt[i * 3 + k] * a.0[k]).sum::<f64>());
    (pos, rt)
}

fn parse_frame(value: &Value) -> Option<Frame> {
    let frame = value.get("$cframe").unwrap_or(value);
    let pos = frame.get("position")?.as_array()?;
    if pos.len() != 3 {
        return None;
    }
    let mut position = [0.; 3];
    for (out, v) in position.iter_mut().zip(pos) {
        *out = v.as_f64().filter(|v| v.is_finite())?;
    }
    Some((position, received_rotation(frame)?))
}

const IDENTITY_FRAME: Frame = ([0., 0., 0.], [1., 0., 0., 0., 1., 0., 0., 0., 1.]);

fn node_pose_revisions(node: &ReadOnlyNode) -> (u64, u64) {
    let revision = |key| {
        node.metadata_field("property_revisions", key)
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    };
    (revision("CFrame"), revision("ReplicationPV"))
}

fn received_frame(view: &WorldView, id: &str) -> Option<Frame> {
    let node = view.read_only_node(id)?;
    let (cframe_rev, pv_rev) = node_pose_revisions(&node);
    let keys = if cframe_rev > pv_rev {
        ["CFrame", "ReplicationPV"]
    } else {
        ["ReplicationPV", "CFrame"]
    };
    keys.into_iter()
        .find_map(|key| parse_frame(&node.property(key)?))
}

/// The newest receipt that set the part's pose.
fn pose_revision(view: &WorldView, id: &str) -> Option<u64> {
    let node = view.read_only_node(id)?;
    let (cframe_rev, pv_rev) = node_pose_revisions(&node);
    Some(cframe_rev.max(pv_rev))
}

fn joint_frame(node: &ReadOnlyNode, key: &str) -> Option<Frame> {
    match node.property(key) {
        Some(v) => parse_frame(&v),
        None => Some(IDENTITY_FRAME),
    }
}

/// Farthest a limb posed from received poses may sit from the root.
const MAX_RECEIVED_OFFSET: f64 = 8.;

fn reference(value: Option<Value>) -> Option<String> {
    value?.get("$ref")?.as_str().map(str::to_owned)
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

/// The character's touchable parts posed from `root_pose`, root first. Parts
/// not joined to the root (directly or through other parts) are left out, as
/// are parts with CanTouch false and parts whose size or shape is unknown.
pub(crate) fn character_parts(
    view: &WorldView,
    parents: &HashMap<String, String>,
    character: &str,
    root: &str,
    root_pose: Frame,
) -> Vec<CharacterPart> {
    // (part a, part b, pose of b relative to a)
    let mut edges: Vec<(String, String, Frame)> = Vec::new();
    let mut parts = HashSet::new();
    let mut stack = vec![character.to_owned()];
    let mut seen = 0usize;
    while let Some(id) = stack.pop() {
        for node in view.child_nodes(&id) {
            seen += 1;
            if seen > MAX_DESCENDANTS {
                return Vec::new();
            }
            let class = node.class_name();
            if isa(class, "BasePart", parents) {
                parts.insert(node.id().to_owned());
            }
            let p0 = reference(node.property("Part0"));
            let p1 = reference(node.property("Part1"));
            if let (Some(p0), Some(p1)) = (p0, p1) {
                if node.property("Enabled") == Some(json!(false)) || p0 == p1 {
                    // A disabled joint does not hold its parts together.
                } else if isa(class, "JointInstance", parents) {
                    if let (Some(c0), Some(c1)) = (joint_frame(&node, "C0"), joint_frame(&node, "C1"))
                    {
                        edges.push((p0, p1, mul(&c0, &inverse(&c1))));
                    }
                } else if class == "WeldConstraint" {
                    if let (Some(f0), Some(f1)) =
                        (received_frame(view, &p0), received_frame(view, &p1))
                    {
                        edges.push((p0, p1, mul(&inverse(&f0), &f1)));
                    }
                }
            }
            stack.push(node.id().to_owned());
        }
    }
    if !parts.contains(root) {
        return Vec::new();
    }
    let mut posed: Vec<(String, Frame)> = vec![(root.to_owned(), root_pose)];
    let mut known: HashMap<String, Frame> = HashMap::from([(root.to_owned(), root_pose)]);
    let mut at = 0;
    while at < posed.len() && posed.len() < MAX_PARTS {
        let (id, frame) = posed[at].clone();
        at += 1;
        for (a, b, rel) in &edges {
            let next = if a == &id && !known.contains_key(b) {
                (b, mul(&frame, rel))
            } else if b == &id && !known.contains_key(a) {
                (a, mul(&frame, &inverse(rel)))
            } else {
                continue;
            };
            if !parts.contains(next.0) {
                continue;
            }
            known.insert(next.0.clone(), next.1);
            posed.push((next.0.clone(), next.1));
        }
    }
    // Parts no received joint reaches (some places' characters arrive without
    // their Motor6Ds) keep the offset from the root that the server last sent
    // for both, when the limb's pose is at least as new as the root's: a
    // later root-only move (a server teleport) would make it stale.
    if let (Some(root_frame), Some(root_revision)) =
        (received_frame(view, root), pose_revision(view, root))
    {
        let to_root = inverse(&root_frame);
        let mut rest: Vec<_> = parts.iter().filter(|id| !known.contains_key(*id)).collect();
        rest.sort();
        for id in rest {
            if posed.len() >= MAX_PARTS {
                break;
            }
            let (Some(frame), Some(revision)) = (received_frame(view, id), pose_revision(view, id))
            else {
                continue;
            };
            let rel = mul(&to_root, &frame);
            if revision < root_revision
                || rel.0.iter().map(|v| v * v).sum::<f64>().sqrt() > MAX_RECEIVED_OFFSET
            {
                continue;
            }
            posed.push((id.clone(), mul(&root_pose, &rel)));
        }
    }
    posed
        .into_iter()
        .filter_map(|(id, (position, rotation))| {
            if scene::field(view, &id, "CanTouch") == Some(json!(false)) {
                return None;
            }
            Some(CharacterPart {
                generation: view.read_only_node(&id)?.created_sequence()?,
                pose: PosedPrimitive {
                    position,
                    rotation,
                    size: scene::size(view, &id)?,
                    // Characters are blocks and meshes; a Part whose Shape
                    // was never received is the Block default.
                    shape: scene::touch_shape(view, &id).unwrap_or(1),
                },
                id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_client_core::world::WorldStore;


    /// The first node is the snapshot; the rest arrive as creations (which
    /// carry a creation sequence, as received parts do).
    fn created(nodes: Value) -> WorldStore {
        let nodes = nodes.as_array().unwrap();
        let mut store = WorldStore::from_snapshot(&json!({"version":1,"sequence":1,"nodes":[nodes[0].clone()]})).unwrap();
        let actions: Vec<_> = nodes[1..].iter().enumerate()
            .map(|(i, n)| json!({"kind":"create","sequence":2 + i,"node":n})).collect();
        store.apply_delta(&json!({"version":1,"delta":true,"sequence":1 + actions.len(),"actions":actions})).unwrap();
        store
    }

    fn cf(p: [i32; 3]) -> Value {
        json!({"$cframe":{"position":p,"rotation":[1,0,0,0,1,0,0,0,1]}})
    }

    /// workspace:GetPartsInPart on a real server (3 Dec 2026,
    /// ~/luraph-agents/touch/overlap.lua): a 0.2 cube probe against a
    /// 1.2 x 2 x 2 target of each PartType. Faces that only meet (gap_touch)
    /// count as touching here; GetPartsInPart needs penetration, which no
    /// moving part can tell apart.
    #[test]
    fn primitive_overlap_matches_roblox_shapes() {
        let probes = [
            ("center", [0., 0., 0.]),
            ("yz_corner", [0., 0.95, 0.95]),
            ("y075", [0., 0.75, 0.]),
            ("y085", [0., 0.85, 0.]),
            ("x07", [0.71, 0., 0.]),
            ("x055", [0.55, 0., 0.]),
            ("top_front", [0., 0.9, -0.9]),
            ("bottom_back", [0., -0.9, 0.9]),
            ("apex_side", [0.5, 0.9, -0.9]),
            ("pen_001", [0.699, 0., 0.]),
        ];
        let roblox = [
            (1, "1111011111"),
            (2, "1011010001"),
            (0, "1000010001"),
            (3, "1100010101"),
            (4, "1000010111"),
        ];
        let identity = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
        for (shape, expected) in roblox {
            let target = PosedPrimitive {
                position: [0., 50., 0.],
                rotation: identity,
                size: [1.2, 2., 2.],
                shape,
            };
            for ((name, offset), want) in probes.iter().zip(expected.chars()) {
                let probe = PosedPrimitive {
                    position: [offset[0], 50. + offset[1], offset[2]],
                    rotation: identity,
                    size: [0.2; 3],
                    shape: 1,
                };
                let got = scene::primitives_overlap(&probe, &target);
                assert_eq!(got, Some(want == '1'), "shape {shape} probe {name}");
                // Symmetric.
                assert_eq!(scene::primitives_overlap(&target, &probe), got);
            }
        }
    }

    #[test]
    fn rotated_mesh_box_and_cylinder_coin() {
        // An R15 foot (MeshPart: its Size box) walking into a coin cylinder
        // turned to stand on its rim (axis along world Z after a yaw of 90).
        let yaw = [0., 0., 1., 0., 1., 0., -1., 0., 0.];
        let coin = PosedPrimitive { position: [0., 2., 0.], rotation: yaw, size: [1.2, 2., 2.], shape: 2 };
        let foot = |x: f64, y: f64| PosedPrimitive {
            position: [x, y, 0.],
            rotation: [1., 0., 0., 0., 1., 0., 0., 0., 1.],
            size: [0.7, 0.3, 1.1],
            shape: 1,
        };
        assert_eq!(scene::primitives_overlap(&foot(0., 1.2), &coin), Some(true));
        // Off the disc's round edge but inside its bounding box.
        assert_eq!(scene::primitives_overlap(&foot(0.95, 1.0), &coin), Some(false));
        assert_eq!(scene::primitives_overlap(&foot(3., 1.2), &coin), Some(false));
        // A ball limb (radius 0.5) against the coin's flat face.
        let ball = |z: f64| PosedPrimitive { position: [0., 2., z], rotation: yaw, size: [1., 1., 1.], shape: 0 };
        assert_eq!(scene::primitives_overlap(&ball(1.05), &coin), Some(true));
        assert_eq!(scene::primitives_overlap(&ball(1.15), &coin), Some(false));
    }

    #[test]
    fn limbs_follow_the_root_through_joints() {
        let store = created(json!([
            {"id":"1:1","class_name":"Workspace","properties":{}},
            {"id":"1:2","class_name":"Model","parent":"1:1","properties":{}},
            {"id":"1:3","class_name":"Part","parent":"1:2","received_creation_complete":true,
             "properties":{"Size":{"$vector3":[2,2,1]},"CFrame":cf([0,3,0])}},
            {"id":"1:4","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([0,3,0])}},
            {"id":"1:5","class_name":"Motor6D","parent":"1:4",
             "properties":{"Part0":{"$ref":"1:3"},"Part1":{"$ref":"1:4"},"C0":cf([0,-1,0]),"C1":cf([0,1,0])}},
            {"id":"1:6","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([9,9,9])}},
            {"id":"1:11","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([1,2,0])}},
            {"id":"1:7","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([0,0,0])}},
            {"id":"1:8","class_name":"WeldConstraint","parent":"1:7",
             "properties":{"Part0":{"$ref":"1:4"},"Part1":{"$ref":"1:7"}}},
            {"id":"1:9","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CanTouch":false,"CFrame":cf([0,0,0])}},
            {"id":"1:10","class_name":"Weld","parent":"1:9",
             "properties":{"Part0":{"$ref":"1:3"},"Part1":{"$ref":"1:9"},"C0":cf([0,0,0]),"C1":cf([0,0,0])}}
        ]));
        let parents = HashMap::from([
            ("Part".into(), "BasePart".into()),
            ("MeshPart".into(), "BasePart".into()),
            ("Motor6D".into(), "JointInstance".into()),
            ("Weld".into(), "JointInstance".into()),
        ]);
        let rot90 = [0., 0., 1., 0., 1., 0., -1., 0., 0.];
        let parts = character_parts(&store.view(), &parents, "1:2", "1:3", ([10., 5., 0.], rot90));
        let ids: Vec<_> = parts.iter().map(|p| p.id.as_str()).collect();
        // 1:6 has no joint and sits too far from the root; 1:11 has no joint
        // and keeps its received offset; 1:9 has CanTouch false.
        assert_eq!(ids, ["1:3", "1:4", "1:7", "1:11"]);
        // Received offset (1, -1, 0) turned by the root's yaw.
        let free = parts[3].pose.position;
        assert!((free[0] - 10.).abs() < 1e-9 && (free[1] - 4.).abs() < 1e-9 && (free[2] + 1.).abs() < 1e-9, "{free:?}");
        assert_eq!(parts[0].pose.shape, 1);
        // C0 * C1^-1 = 2 studs down, independent of the root's yaw.
        let limb = parts[1].pose.position;
        assert!((limb[0] - 10.).abs() < 1e-9 && (limb[1] - 3.).abs() < 1e-9 && limb[2].abs() < 1e-9);
        // The WeldConstraint keeps its received offset (3 down from 1:4).
        let welded = parts[2].pose.position;
        assert!((welded[1] - 0.).abs() < 1e-9 && (welded[0] - 10.).abs() < 1e-9);
    }

    #[test]
    fn received_frame_uses_newer_property_revision_and_joints_default_identity_cframes() {
        let mut store = created(json!([
            {"id":"1:1","class_name":"Workspace","properties":{}},
            {"id":"1:2","class_name":"Model","parent":"1:1","properties":{}},
            {"id":"1:3","class_name":"Part","parent":"1:2","received_creation_complete":true,
             "properties":{"Size":{"$vector3":[2,2,1]},"CFrame":cf([0,3,0])}},
            {"id":"1:4","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([0,5,0])}},
            // Omitted C0 and C1 -> both default to identity, so 1:4 sits at root_pose.
            {"id":"1:5","class_name":"Motor6D","parent":"1:4",
             "properties":{"Part0":{"$ref":"1:3"},"Part1":{"$ref":"1:4"}}},
            // Omitted C1 only, valid C0 = (0, 2, 0).
            {"id":"1:6","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([0,0,0])}},
            {"id":"1:7","class_name":"Weld","parent":"1:6",
             "properties":{"Part0":{"$ref":"1:3"},"Part1":{"$ref":"1:6"},"C0":cf([0,2,0])}},
            // Malformed C0 must still reject the joint edge.
            {"id":"1:8","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([0,99,0])}},
            {"id":"1:9","class_name":"Weld","parent":"1:8",
             "properties":{"Part0":{"$ref":"1:3"},"Part1":{"$ref":"1:8"},"C0":"not_a_cframe"}},
            // WeldConstraint limb: initially CFrame=[0,4,0], later ReplicationPV=[0,6,0] at higher rev.
            {"id":"1:10","class_name":"MeshPart","parent":"1:2",
             "properties":{"Size":{"$vector3":[1,1,1]},"CFrame":cf([0,4,0])}},
            {"id":"1:11","class_name":"WeldConstraint","parent":"1:10",
             "properties":{"Part0":{"$ref":"1:3"},"Part1":{"$ref":"1:10"}}}
        ]));
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":50,"actions":[
                {"kind":"set","sequence":50,"id":"1:10","fields":{"ReplicationPV":cf([0,6,0])}}
            ]}))
            .unwrap();
        let parents = HashMap::from([
            ("Part".into(), "BasePart".into()),
            ("MeshPart".into(), "BasePart".into()),
            ("Motor6D".into(), "JointInstance".into()),
            ("Weld".into(), "JointInstance".into()),
        ]);
        let id_rot = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
        let parts = character_parts(&store.view(), &parents, "1:2", "1:3", ([10., 20., 0.], id_rot));
        let by_id: HashMap<_, _> = parts.iter().map(|p| (p.id.as_str(), p.pose.position)).collect();
        assert!(!by_id.contains_key("1:8"), "malformed C0 joint must not attach 1:8");
        assert_eq!(by_id.get("1:4").copied(), Some([10., 20., 0.]));
        assert_eq!(by_id.get("1:6").copied(), Some([10., 22., 0.]));
        // 1:10's ReplicationPV (y=6) is newer than CFrame (y=4), so offset from root (y=3) is +3.
        assert_eq!(by_id.get("1:10").copied(), Some([10., 23., 0.]));

        // Now set CFrame at an even newer sequence (60) -> CFrame supersedes ReplicationPV.
        store
            .apply_delta(&json!({"version":1,"delta":true,"sequence":60,"actions":[
                {"kind":"set","sequence":60,"id":"1:10","fields":{"CFrame":cf([0,1,0])}}
            ]}))
            .unwrap();
        let parts = character_parts(&store.view(), &parents, "1:2", "1:3", ([10., 20., 0.], id_rot));
        let by_id: HashMap<_, _> = parts.iter().map(|p| (p.id.as_str(), p.pose.position)).collect();
        // 1:10's CFrame (y=1) is newer than ReplicationPV (y=6), so offset from root (y=3) is -2.
        assert_eq!(by_id.get("1:10").copied(), Some([10., 18., 0.]));
    }
}
