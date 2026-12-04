//! Physics-only reads of received values and pinned constructor defaults.
//! Defaults require a fully decoded creation record (ordinary or streamed),
//! or an identified global service. They never establish network ownership.

use rove_client_core::world::WorldView;
use serde_json::Value;
use std::sync::OnceLock;

fn constructors() -> &'static Value {
    static VALUES: OnceLock<Value> = OnceLock::new();
    VALUES.get_or_init(|| {
        serde_json::from_str(include_str!("../../runtime/physics-constructors-745.json"))
            .expect("pinned constructor catalog")
    })
}

pub fn constructor_known(view: &WorldView, id: &str) -> bool {
    let Some(node) = view.read_only_node(id) else {
        return false;
    };
    if node.record_field("received_creation_complete") == Some(Value::Bool(true)) {
        return true;
    }
    // Workspace is a global singleton service; snapshot and streamed worlds may
    // omit transport-only top_container_flags.
    node.class_name() == "Workspace"
}

fn is_basepart_class(class: &str) -> bool {
    matches!(
        class,
        "CornerWedgePart"
            | "FlagStand"
            | "IntersectOperation"
            | "MeshPart"
            | "NegateOperation"
            | "Part"
            | "PartOperation"
            | "Seat"
            | "SkateboardPlatform"
            | "SpawnLocation"
            | "TrussPart"
            | "UnionOperation"
            | "VehicleSeat"
            | "WedgePart"
    )
}

pub fn property(view: &WorldView, id: &str, name: &str) -> Option<Value> {
    if let Some(value) = view.get_property(id, name) {
        return Some(value);
    }
    if !matches!(
        name,
        "Anchored"
            | "CanCollide"
            | "CanTouch"
            | "Gravity"
            | "WalkSpeed"
            | "HipHeight"
            | "RigType"
            | "Shape"
            | "Size"
    ) || !constructor_known(view, id)
    {
        return None;
    }
    let class = view.class_name(id)?;
    match (class, name) {
        ("Workspace", "Gravity") => return Some(Value::from(196.2)),
        ("Humanoid", "RigType") => return Some(Value::from(0)),
        ("Part", "Shape") => return Some(Value::from(1)),
        (_, "CanTouch") if is_basepart_class(class) => return Some(Value::Bool(true)),
        _ => {}
    }
    constructors()
        .get("classes")?
        .get(class)?
        .get("properties")?
        .get(name)?
        .get("value")
        .cloned()
}

pub fn vector(value: Option<Value>) -> Option<[f64; 3]> {
    let value = value?;
    let values = value.get("$vector3").unwrap_or(&value).as_array()?;
    if values.len() != 3 {
        return None;
    }
    let mut result = [0.; 3];
    for (output, value) in result.iter_mut().zip(values) {
        *output = value.as_f64().filter(|n| n.is_finite())?;
    }
    Some(result)
}

pub fn frame(view: &WorldView, id: &str) -> Option<Value> {
    let node = view.read_only_node(id)?;
    let revision = |key| {
        node.metadata_field("property_revisions", key)
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    };
    let keys = if revision("CFrame") > revision("ReplicationPV") {
        ["CFrame", "ReplicationPV"]
    } else {
        ["ReplicationPV", "CFrame"]
    };
    keys.into_iter().find_map(|key| {
        let value = node.property(key)?;
        let frame = value.get("$cframe").cloned().unwrap_or(value);
        vector(frame.get("position").cloned())?;
        Some(frame)
    })
}

pub fn name_is(view: &WorldView, id: &str, expected: &str) -> bool {
    if let Some(name) = view.name(id) {
        return name == expected;
    }
    match view.get_property(id, "Name") {
        Some(Value::String(name)) => name == expected,
        Some(Value::Object(value)) if value.len() == 1 => value
            .get("$bytes_hex")
            .and_then(Value::as_str)
            .and_then(|hex| rove_client_core::runtime_snapshot::decode_name_hex(hex).ok())
            .is_some_and(|name| name == expected),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_client_core::world::WorldStore;
    use serde_json::json;

    #[test]
    fn physics_defaults_equal_the_pinned_constructor_values() {
        let source: Value =
            serde_json::from_str(include_str!("../../runtime/class-constructors-745.json"))
                .unwrap();
        for (class, entry) in constructors()["classes"].as_object().unwrap() {
            for (name, property) in entry["properties"].as_object().unwrap() {
                assert_eq!(
                    property["value"],
                    source["classes"][class]["properties"][name]["value"]
                );
            }
        }
    }

    #[test]
    fn incomplete_creation_stays_unknown_and_received_false_is_preserved() {
        let source = json!({"version":1,"nodes":[
            {"id":"1:1","class_name":"Part","properties":{}},
            {"id":"1:2","class_name":"Part","received_creation_complete":true,"properties":{}},
            {"id":"1:3","class_name":"Part","received_creation_complete":true,
                "properties":{"Anchored":true,"CanCollide":false}}
        ]});
        let world = WorldStore::from_snapshot(&source).unwrap();
        let view = world.view();
        assert_eq!(property(&view, "1:1", "Anchored"), None);
        assert_eq!(property(&view, "1:2", "Anchored"), Some(json!(false)));
        assert_eq!(property(&view, "1:2", "CanCollide"), Some(json!(true)));
        assert_eq!(property(&view, "1:3", "Anchored"), Some(json!(true)));
        assert_eq!(property(&view, "1:3", "CanCollide"), Some(json!(false)));
        assert_eq!(property(&view, "1:2", "NetworkOwnerV3"), None);
    }

    #[test]
    fn workspace_gravity_and_part_humanoid_defaults_resolve_without_container_flags() {
        let source = json!({"version":1,"nodes":[
            {"id":"ws","class_name":"Workspace","properties":{}},
            {"id":"ws_custom","class_name":"Workspace","properties":{"Gravity":50.0}},
            {"id":"spawn","class_name":"SpawnLocation","received_creation_complete":true,"properties":{}},
            {"id":"wedge","class_name":"WedgePart","received_creation_complete":true,"properties":{}},
            {"id":"cwedge","class_name":"CornerWedgePart","received_creation_complete":true,"properties":{}},
            {"id":"truss","class_name":"TrussPart","received_creation_complete":true,"properties":{}},
            {"id":"mesh","class_name":"MeshPart","received_creation_complete":true,"properties":{}},
            {"id":"part","class_name":"Part","received_creation_complete":true,"properties":{}},
            {"id":"hum","class_name":"Humanoid","received_creation_complete":true,"properties":{}},
            {"id":"hum_incomplete","class_name":"Humanoid","properties":{}}
        ]});
        let world = WorldStore::from_snapshot(&source).unwrap();
        let view = world.view();
        assert!(constructor_known(&view, "ws"));
        assert_eq!(property(&view, "ws", "Gravity"), Some(json!(196.2)));
        assert_eq!(property(&view, "ws_custom", "Gravity"), Some(json!(50.0)));
        assert_eq!(property(&view, "ws", "StreamingEnabled"), None);
        for id in ["spawn", "wedge", "cwedge", "truss", "mesh", "part"] {
            assert_eq!(property(&view, id, "Anchored"), Some(json!(false)), "{id}");
            assert_eq!(property(&view, id, "CanCollide"), Some(json!(true)), "{id}");
            assert_eq!(property(&view, id, "CanTouch"), Some(json!(true)), "{id}");
            assert!(vector(property(&view, id, "Size")).is_some(), "{id}");
        }
        assert_eq!(property(&view, "part", "Shape"), Some(json!(1)));
        assert_eq!(property(&view, "hum", "WalkSpeed"), Some(json!(16)));
        assert_eq!(property(&view, "hum", "HipHeight"), Some(json!(0)));
        assert_eq!(property(&view, "hum", "RigType"), Some(json!(0)));
        assert_eq!(property(&view, "hum_incomplete", "WalkSpeed"), None);
    }
}
