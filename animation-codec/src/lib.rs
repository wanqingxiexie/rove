//! Data-only conversion of bounded RBXM KeyframeSequence assets. No scripts run.
use rbx_dom_weak::types::CFrame;
use serde_json::{json, Value};
use std::io::Read;

mod lean;
pub mod packed;
use lean::{Dom, Node, PropRef};
use packed::Packer;

pub const MAX_INPUT: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 65_536;

fn word(data: &[u8], at: usize) -> Result<usize, &'static str> {
    let bytes = data.get(at..at + 4).ok_or("truncated_header")?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()) as usize)
}

fn validate_container(data: &[u8]) -> Result<(), &'static str> {
    if data.len() > MAX_INPUT
        || data.len() < 32
        || &data[..14] != b"<roblox!\x89\xff\r\n\x1a\n"
        || data[14..16] != [0, 0]
    {
        return Err("unsupported_container");
    }
    if word(data, 16)? > 128 || word(data, 20)? > MAX_NODES {
        return Err("instance_limit");
    }
    let mut cursor = 32;
    let mut expanded = 0usize;
    while cursor < data.len() {
        let compressed = word(data, cursor + 4)?;
        let plain = word(data, cursor + 8)?;
        expanded = expanded.checked_add(plain).ok_or("expansion_limit")?;
        if plain > 8 * 1024 * 1024 || expanded > 32 * 1024 * 1024 {
            return Err("expansion_limit");
        }
        let size = if compressed == 0 { plain } else { compressed };
        let end = cursor.checked_add(16 + size).ok_or("truncated_chunk")?;
        if end > data.len() {
            return Err("truncated_chunk");
        }
        if data[cursor..cursor + 4] == *b"END\0" {
            return if end == data.len() {
                Ok(())
            } else {
                Err("trailing_data")
            };
        }
        cursor = end;
    }
    Err("missing_end_chunk")
}

fn number<Id>(node: &Node<Id>, key: &str, default: f64) -> Result<f64, &'static str> {
    let value = match node.props.get(key) {
        PropRef::F32(v) => v as f64,
        PropRef::F64(v) => v,
        PropRef::Missing => default,
        _ => return Err("invalid_numeric_property"),
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err("nonfinite_property")
    }
}

fn enumeration<Id>(node: &Node<Id>, key: &str) -> Result<Value, &'static str> {
    match node.props.get(key) {
        PropRef::Enum(v) => Ok(json!(v)),
        PropRef::Missing => Ok(Value::Null),
        _ => Err("invalid_enum_property"),
    }
}

fn rig_data<Id>(node: &Node<Id>) -> Result<Value, &'static str> {
    if !node.children.is_empty() {
        return Err("unsupported_rig_data_children");
    }
    let mut fields = serde_json::Map::new();
    for key in [
        "label",
        "name",
        "parent",
        "preTransform",
        "postTransform",
        "transform",
    ] {
        let value = node.props.get(key);
        if !matches!(value, PropRef::Missing) {
            let bytes: &[u8] = match value {
                PropRef::Bin(v) => v,
                PropRef::Str(v) => v.as_bytes(),
                _ => return Err("unsupported_rig_data_field"),
            };
            if bytes.len() > MAX_INPUT {
                return Err("rig_data_size_limit");
            }
            const HEX: &[u8] = b"0123456789abcdef";
            let mut encoded = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                encoded.push(HEX[(byte >> 4) as usize] as char);
                encoded.push(HEX[(byte & 15) as usize] as char);
            }
            fields.insert(key.to_owned(), json!({"bytes_hex":encoded}));
        }
    }
    // Retargeting must consume these fields before claiming rig-data support.
    // Preserve exact bytes rather than silently dropping the auxiliary record.
    Ok(json!({"name":node.name,"fields":fields,"interpreted":false}))
}

fn pose<D: Dom>(
    dom: &D,
    reference: D::Id,
    parent: &[String],
    depth: usize,
    output: &mut Vec<Value>,
    numbers: &mut Vec<Value>,
) -> Result<(), &'static str> {
    if depth > 64 || output.len() + numbers.len() >= MAX_NODES {
        return Err("pose_limit");
    }
    let node = dom.get(reference).ok_or("missing_instance")?;
    if node.class != "Pose" {
        return Err("unsupported_pose_child");
    }
    if node.name.len() > 256 {
        return Err("pose_name_limit");
    }
    let frame = match node.props.get("CFrame") {
        PropRef::CFrame(v) => *v,
        PropRef::Missing => CFrame::identity(),
        _ => return Err("invalid_pose_frame"),
    };
    let p = frame.position;
    let m = frame.orientation;
    let position = [p.x, p.y, p.z];
    let rotation = [
        m.x.x, m.x.y, m.x.z, m.y.x, m.y.y, m.y.z, m.z.x, m.z.y, m.z.z,
    ];
    if !position
        .iter()
        .chain(rotation.iter())
        .all(|v| v.is_finite())
    {
        return Err("nonfinite_pose_frame");
    }
    let mut path = parent.to_vec();
    path.push(node.name.to_owned());
    let mut sample = json!({"path":path,"position":position,"rotation":rotation});
    // Version-1 consumers default to weight 1 and Linear/In. Omitting those
    // values avoids repeating them tens of thousands of times in real clips.
    let weight = number(&node, "Weight", 1.0)?;
    if weight != 1.0 {
        sample["weight"] = json!(weight);
    }
    // Pose.MaskWeight is PropertySerialization::DoesNotSerialize, so decoded
    // files omit it; packed.rs and animation_clip.rs keep sparse runtime
    // mask_weight support for RegisterAnimationClip.
    for key in ["EasingStyle", "EasingDirection"] {
        let value = enumeration(&node, key)?;
        if !value.is_null() && value != 0 {
            sample[if key == "EasingStyle" {
                "easing_style"
            } else {
                "easing_direction"
            }] = value;
        }
    }
    output.push(sample);
    for reference in node.children {
        let child = dom.get(*reference).ok_or("missing_pose_child")?;
        if child.class == "Pose" {
            pose(dom, *reference, &path, depth + 1, output, numbers)?;
        } else if child.class == "Folder"
            && child.name == "FaceControls"
            && node.name == "Head"
        {
            // NumberPose is the documented facial channel hierarchy beneath a
            // Head Pose. Preserve scalar samples separately from joint CFrames.
            // Clamping belongs to evaluation; decoding retains the stored value.
            for reference in child.children {
                if output.len() + numbers.len() >= MAX_NODES {
                    return Err("pose_limit");
                }
                let scalar = dom.get(*reference).ok_or("missing_number_pose")?;
                if scalar.class != "NumberPose" || !scalar.children.is_empty() {
                    return Err("unsupported_face_controls_child");
                }
                if scalar.name.len() > 256 {
                    return Err("pose_name_limit");
                }
                let mut channel = path.clone();
                channel.push("FaceControls".to_owned());
                channel.push(scalar.name.to_owned());
                numbers.push(json!({"path":channel,"value":number(&scalar,"Value",0.0)?,
                    "weight":number(&scalar,"Weight",1.0)?,
                    "easing_style":enumeration(&scalar,"EasingStyle")?,
                    "easing_direction":enumeration(&scalar,"EasingDirection")?}));
            }
        }
        // Roblox reads only Pose children (and a Head's FaceControls); anything
        // else an editor left behind (Moon Animator's "Null" IntValue) is
        // ignored. Checked on a Roblox server with rbxassetid://122257458498464.
    }
    Ok(())
}

pub fn decode(data: &[u8]) -> Result<Value, &'static str> {
    decode_with(data, &mut None)
}

/// `decode`, with each keyframe's rows packed as they are decoded (see
/// `packed`), and the encoded length of the clip `decode` would return.
pub fn decode_packed(data: &[u8]) -> Result<(Value, usize), &'static str> {
    let mut packer = Some(Packer::new());
    let mut clip = decode_with(data, &mut packer)?;
    let len = packer.take().unwrap().finish(&mut clip);
    Ok((clip, len))
}

fn decode_with(data: &[u8], packer: &mut Option<Packer>) -> Result<Value, &'static str> {
    if data.is_empty() || data.len() > MAX_INPUT {
        return Err("input_size_limit");
    }
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(data)
            .take((MAX_INPUT + 1) as u64)
            .read_to_end(&mut plain)
            .map_err(|_| "invalid_compression")?;
        if plain.len() > MAX_INPUT {
            return Err("expansion_limit");
        }
        return decode_plain(&plain, packer);
    }
    decode_plain(data, packer)
}

fn decode_plain(data: &[u8], packer: &mut Option<Packer>) -> Result<Value, &'static str> {
    let dom = if data.starts_with(b"<roblox!") {
        validate_container(data)?;
        // Most assets: read without building a WeakDom (see `lean`). The tree
        // is freed before the clip JSON is handed on.
        if let Some(tree) = lean::read(data) {
            return decode_dom(&tree, packer);
        }
        rbx_binary::from_reader(data).map_err(|_| "model_decode_failed")?
    } else {
        validate_xml(data)?;
        if let Some(tree) = lean::read_xml(data) {
            return decode_dom(&tree, packer);
        }
        rbx_xml::from_reader_default(data).map_err(|_| "model_decode_failed")?
    };
    decode_dom(&dom, packer)
}

fn validate_xml(data: &[u8]) -> Result<(), &'static str> {
    let text = std::str::from_utf8(data).map_err(|_| "unsupported_container")?;
    if !text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with('<')
        || text.contains("<!DOCTYPE")
        || text.contains("<!ENTITY")
    {
        return Err("unsupported_container");
    }
    let mut depth = 0usize;
    let mut nodes = 0usize;
    let mut events = 0usize;
    for event in xml::reader::EventReader::new(data) {
        events += 1;
        if events > 400_000 {
            return Err("xml_event_limit");
        }
        match event.map_err(|_| "model_decode_failed")? {
            xml::reader::XmlEvent::StartElement { name, .. } => {
                depth += 1;
                if depth > 128 {
                    return Err("pose_limit");
                }
                if name.local_name == "Item" {
                    nodes += 1;
                    if nodes > MAX_NODES {
                        return Err("instance_limit");
                    }
                }
            }
            xml::reader::XmlEvent::EndElement { .. } => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn decode_dom<D: Dom>(dom: &D, packer: &mut Option<Packer>) -> Result<Value, &'static str> {
    if dom.roots().len() != 1 {
        return Err("expected_one_animation_clip");
    }
    let clip = dom.get(dom.roots()[0]).ok_or("missing_clip")?;
    if clip.class == "CurveAnimation" {
        return curves::decode(dom, &clip, packer);
    }
    keyframes(dom, &clip, packer)
}

/// A keyframe's rows: packed when decoding for the client.
fn rows(packer: &mut Option<Packer>, rows: Vec<Value>, numbers: bool) -> Value {
    match packer {
        Some(packer) => packer.pack(rows, numbers),
        None => Value::Array(rows),
    }
}

fn keyframes<D: Dom>(
    dom: &D,
    clip: &Node<D::Id>,
    packer: &mut Option<Packer>,
) -> Result<Value, &'static str> {
    if clip.class != "KeyframeSequence" {
        return Err("unsupported_animation_clip");
    }
    let looped = match clip.props.get("Loop") {
        PropRef::Bool(v) => v,
        PropRef::Missing => true, // Measured KeyframeSequence constructor default.
        _ => return Err("invalid_loop_property"),
    };
    let mut frames = Vec::new();
    let mut rigs = Vec::new();
    for reference in clip.children {
        let node = dom.get(*reference).ok_or("missing_keyframe")?;
        if node.class == "AnimationRigData" {
            rigs.push(rig_data(&node)?);
            continue;
        }
        if node.class != "Keyframe" {
            // Not part of the animation; Roblox's GetKeyframes skips it too.
            continue;
        }
        let time = number(&node, "Time", 0.0)?;
        if !(0.0..=86400.0).contains(&time) {
            return Err("keyframe_time_limit");
        }
        let mut poses = Vec::new();
        let mut numbers = Vec::new();
        let mut markers = Vec::new();
        for child_ref in node.children {
            let child = dom.get(*child_ref).ok_or("missing_keyframe_child")?;
            if child.class == "Pose" {
                pose(dom, *child_ref, &[], 0, &mut poses, &mut numbers)?;
            } else if child.class == "KeyframeMarker" {
                let value = match child.props.get("Value") {
                    PropRef::Str(v) => v,
                    PropRef::Missing => "",
                    _ => return Err("invalid_marker_value"),
                };
                if child.name.len() > 256 || value.len() > 4096 {
                    return Err("marker_size_limit");
                }
                markers.push(json!({"name":child.name,"value":value}));
            }
            // Other children are not poses; Roblox ignores them.
        }
        frames.push(object([
            ("time", json!(time)),
            ("name", json!(node.name)),
            ("poses", rows(packer, poses, false)),
            ("number_poses", rows(packer, numbers, true)),
            ("markers", Value::Array(markers)),
        ]));
    }
    // A sequence without keyframes loads on Roblox as a zero-length track
    // (rbxassetid://14618196485: Length 0, plays without error).
    frames.sort_by(|a, b| {
        a["time"]
            .as_f64()
            .unwrap()
            .total_cmp(&b["time"].as_f64().unwrap())
    });
    let length = frames.last().map_or(json!(0.0), |frame| frame["time"].clone());
    Ok(object([
        ("version", json!(1)),
        ("kind", json!("KeyframeSequence")),
        ("name", json!(clip.name)),
        ("looped", json!(looped)),
        ("authored_hip_height", json!(number(clip, "AuthoredHipHeight", 1.35)?)),
        ("priority", json!(enumeration(clip, "Priority")?)),
        ("length", length),
        ("keyframes", Value::Array(frames)),
        ("rig_data", Value::Array(rigs)),
    ]))
}

/// A JSON object that takes its values by move. `json!` serializes each
/// interpolated value into a fresh copy, which for a clip's keyframes held two
/// full copies of a large animation in memory at once.
fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
}

mod curves {
    //! CurveAnimation: per-joint Folder hierarchy with Vector3Curve
    //! "Position" and EulerRotationCurve "Rotation" (FloatCurve X/Y/Z), plus
    //! FaceControls FloatCurves. Curves are sampled into the same keyframe
    //! clip a KeyframeSequence produces.
    use super::*;

    /// FloatCurve key: interpolation (0 Constant, 1 Linear, 2 Cubic), value,
    /// left/right tangent (value per second), time in seconds.
    #[derive(Clone, Copy)]
    struct Key {
        mode: u8,
        value: f64,
        left: f64,
        right: f64,
        time: f64,
    }

    const TICKS_PER_SECOND: f64 = 2400.0;
    const SAMPLE_RATE: f64 = 30.0;

    fn f32_at(b: &[u8], at: usize) -> Option<f64> {
        Some(f32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as f64)
    }
    fn u32_at(b: &[u8], at: usize) -> Option<usize> {
        Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
    }

    /// FloatCurve.ValuesAndTimes: u32 version (2), u32 n, n keys of 14 bytes
    /// (u8 mode, u8 tangent flags, f32 value, f32 left, f32 right), then u32
    /// version (1), u32 n, n u32 times in 1/2400 s ticks.
    fn float_keys<Id>(node: &Node<Id>) -> Option<Vec<Key>> {
        let bytes: &[u8] = match node.props.get("ValuesAndTimes") {
            PropRef::Bin(v) => v,
            _ => return None,
        };
        if u32_at(bytes, 0)? != 2 {
            return None;
        }
        let n = u32_at(bytes, 4)?;
        if n > 100_000 {
            return None;
        }
        let times_at = 8 + n * 14;
        if u32_at(bytes, times_at)? != 1 || u32_at(bytes, times_at + 4)? != n {
            return None;
        }
        let mut keys = Vec::with_capacity(n);
        for i in 0..n {
            let at = 8 + i * 14;
            let key = Key {
                mode: *bytes.get(at)?,
                value: f32_at(bytes, at + 2)?,
                left: f32_at(bytes, at + 6)?,
                right: f32_at(bytes, at + 10)?,
                time: u32_at(bytes, times_at + 8 + i * 4)? as f64 / TICKS_PER_SECOND,
            };
            if !(key.value.is_finite() && key.left.is_finite() && key.right.is_finite()) {
                return None;
            }
            keys.push(key);
        }
        keys.sort_by(|a, b| a.time.total_cmp(&b.time));
        Some(keys)
    }

    fn sample(keys: &[Key], t: f64) -> f64 {
        let Some(first) = keys.first() else { return 0.0 };
        if t <= first.time {
            return first.value;
        }
        let last = keys[keys.len() - 1];
        if t >= last.time {
            return last.value;
        }
        let i = keys.partition_point(|k| k.time <= t) - 1;
        let (a, b) = (keys[i], keys[i + 1]);
        let dt = b.time - a.time;
        if dt <= 0.0 {
            return b.value;
        }
        let u = (t - a.time) / dt;
        match a.mode {
            0 => a.value,
            1 => a.value + (b.value - a.value) * u,
            _ => {
                let (u2, u3) = (u * u, u * u * u);
                (2.0 * u3 - 3.0 * u2 + 1.0) * a.value
                    + (u3 - 2.0 * u2 + u) * dt * a.right
                    + (-2.0 * u3 + 3.0 * u2) * b.value
                    + (u3 - u2) * dt * b.left
            }
        }
    }

    struct Channel {
        path: Vec<String>,
        position: [Vec<Key>; 3],
        rotation: [Vec<Key>; 3],
        order: u32,
    }
    struct NumberChannel {
        path: Vec<String>,
        keys: Vec<Key>,
    }

    fn component<D: Dom>(dom: &D, curve: &Node<D::Id>, axis: &str) -> Vec<Key> {
        curve
            .children
            .iter()
            .filter_map(|r| dom.get(*r))
            .find(|c| c.class == "FloatCurve" && c.name == axis)
            .and_then(|c| float_keys(&c))
            .unwrap_or_default()
    }

    fn walk<D: Dom>(
        dom: &D,
        folder: &Node<D::Id>,
        path: &mut Vec<String>,
        depth: usize,
        channels: &mut Vec<Channel>,
        numbers: &mut Vec<NumberChannel>,
    ) -> Result<(), &'static str> {
        if depth > 64 || channels.len() + numbers.len() > 4096 {
            return Err("pose_limit");
        }
        let mut channel = Channel {
            path: path.clone(),
            position: Default::default(),
            rotation: Default::default(),
            order: 0,
        };
        let mut has = false;
        for r in folder.children {
            let Some(child) = dom.get(*r) else { continue };
            match (child.class, child.name) {
                ("Vector3Curve", "Position") => {
                    channel.position = ["X", "Y", "Z"].map(|a| component(dom, &child, a));
                    has = true;
                }
                ("EulerRotationCurve", "Rotation") => {
                    channel.rotation = ["X", "Y", "Z"].map(|a| component(dom, &child, a));
                    channel.order = match child.props.get("RotationOrder") {
                        PropRef::Enum(v) => v,
                        _ => 0,
                    };
                    has = true;
                }
                ("Folder", "FaceControls") => {
                    for r in child.children {
                        let Some(curve) = dom.get(*r) else { continue };
                        if curve.class == "FloatCurve" {
                            if let Some(keys) = float_keys(&curve) {
                                let mut p = path.clone();
                                p.push("FaceControls".into());
                                p.push(curve.name.to_owned());
                                numbers.push(NumberChannel { path: p, keys });
                            }
                        }
                    }
                }
                ("Folder", name) => {
                    path.push(name.to_owned());
                    walk(dom, &child, path, depth + 1, channels, numbers)?;
                    path.pop();
                }
                _ => {} // RotationCurve, MarkerCurve ...: not sampled.
            }
        }
        if has && !channel.path.is_empty() {
            channels.push(channel);
        }
        Ok(())
    }

    fn axis(which: u8, a: f64) -> [[f64; 3]; 3] {
        let (s, c) = a.sin_cos();
        match which {
            b'X' => [[1., 0., 0.], [0., c, -s], [0., s, c]],
            b'Y' => [[c, 0., s], [0., 1., 0.], [-s, 0., c]],
            _ => [[c, -s, 0.], [s, c, 0.], [0., 0., 1.]],
        }
    }
    fn mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
        let mut out = [[0.; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        out
    }
    /// Euler angles in Enum.RotationOrder (XYZ, XZY, YZX, YXZ, ZXY, ZYX):
    /// CFrame.fromEulerAngles composes them left to right, so XYZ is
    /// CFrame.Angles(x, y, z).
    fn euler(order: u32, x: f64, y: f64, z: f64) -> [f64; 9] {
        let names: &[u8; 3] = match order {
            1 => b"XZY",
            2 => b"YZX",
            3 => b"YXZ",
            4 => b"ZXY",
            5 => b"ZYX",
            _ => b"XYZ",
        };
        let angle = |c: u8| match c {
            b'X' => x,
            b'Y' => y,
            _ => z,
        };
        let m = mul(mul(axis(names[0], angle(names[0])), axis(names[1], angle(names[1]))), axis(names[2], angle(names[2])));
        [m[0][0], m[0][1], m[0][2], m[1][0], m[1][1], m[1][2], m[2][0], m[2][1], m[2][2]]
    }

    pub(super) fn decode<D: Dom>(
        dom: &D,
        clip: &Node<D::Id>,
        packer: &mut Option<Packer>,
    ) -> Result<Value, &'static str> {
        let looped = match clip.props.get("Loop") {
            PropRef::Bool(v) => v,
            _ => true,
        };
        let mut channels = Vec::new();
        let mut numbers = Vec::new();
        for r in clip.children {
            let Some(root) = dom.get(*r) else { continue };
            if root.class == "Folder" {
                let mut path = vec![root.name.to_owned()];
                walk(dom, &root, &mut path, 0, &mut channels, &mut numbers)?;
            }
        }
        if channels.is_empty() && numbers.is_empty() {
            return Err("empty_curve_animation");
        }
        let mut times: Vec<f64> = channels
            .iter()
            .flat_map(|c| c.position.iter().chain(c.rotation.iter()))
            .chain(numbers.iter().map(|n| &n.keys))
            .flat_map(|keys| keys.iter().map(|k| k.time))
            .collect();
        let length = times.iter().cloned().fold(0.0f64, f64::max);
        if !(0.0..=86400.0).contains(&length) {
            return Err("keyframe_time_limit");
        }
        // Resample cubic curves on a grid as well as at every key, within the
        // engine's sample budget.
        let per_frame = (channels.len() + numbers.len()).max(1);
        let budget = (60_000 / per_frame).max(2);
        let steps = ((length * SAMPLE_RATE).ceil() as usize).min(budget);
        for i in 0..=steps {
            times.push(if steps == 0 { 0.0 } else { length * i as f64 / steps as f64 });
        }
        times.sort_by(|a, b| a.total_cmp(b));
        times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
        if times.len() > budget {
            let stride = times.len().div_ceil(budget);
            let last = *times.last().unwrap();
            times = times.into_iter().step_by(stride).collect();
            if *times.last().unwrap() != last {
                times.push(last);
            }
        }
        let frames: Vec<Value> = times
            .iter()
            .map(|&t| {
                let poses: Vec<Value> = channels
                    .iter()
                    .map(|c| {
                        let position = [0, 1, 2].map(|i| sample(&c.position[i], t));
                        let r = [0, 1, 2].map(|i| sample(&c.rotation[i], t));
                        json!({"path":c.path,"position":position,"rotation":euler(c.order, r[0], r[1], r[2])})
                    })
                    .collect();
                let number_poses: Vec<Value> = numbers
                    .iter()
                    .map(|n| json!({"path":n.path,"value":sample(&n.keys, t),"weight":1.0,
                        "easing_style":Value::Null,"easing_direction":Value::Null}))
                    .collect();
                object([
                    ("time", json!(t)),
                    ("name", json!("Keyframe")),
                    ("poses", rows(packer, poses, false)),
                    ("number_poses", rows(packer, number_poses, true)),
                    ("markers", json!([])),
                ])
            })
            .collect();
        Ok(object([
            ("version", json!(1)),
            ("kind", json!("KeyframeSequence")),
            ("name", json!(clip.name)),
            ("looped", json!(looped)),
            ("authored_hip_height", json!(1.35)),
            ("priority", json!(enumeration(clip, "Priority")?)),
            ("length", json!(length)),
            ("keyframes", Value::Array(frames)),
            ("rig_data", json!([])),
        ]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{
        types::{BinaryString, Enum, Matrix3, Vector3},
        InstanceBuilder, WeakDom,
    };

    #[test]
    fn xml_and_gzip_decode_the_same_pose_channels() {
        use std::io::Write;
        let xml = include_bytes!("../../tests/fixtures/animations/two-keyframes.rbxmx");
        let plain = decode(xml).unwrap();
        assert_eq!(plain["length"], 2.0);
        assert_eq!(
            plain["keyframes"][1]["poses"][1]["position"],
            json!([4.0, 0.0, 0.0])
        );
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(xml).unwrap();
        assert_eq!(decode(&encoder.finish().unwrap()).unwrap(), plain);
        // Read by the lean XML reader, with what rbx_xml's tree gives.
        let tree = lean::read_xml(xml).unwrap();
        let reference = decode_dom(&rbx_xml::from_reader_default(&xml[..]).unwrap(), &mut None);
        assert_eq!(decode_dom(&tree, &mut None), reference);
        assert_eq!(Ok(plain.clone()), reference);
        let (clip, len) = decode_packed(xml).unwrap();
        assert!(clip["keyframes"][1]["poses"].is_string());
        assert_eq!(packed::expand(&clip).unwrap(), plain);
        assert_eq!(len, packed::encoded_len(&plain));
    }

    #[test]
    fn xml_preflight_and_gzip_expansion_are_bounded() {
        use std::io::Write;
        assert_eq!(
            decode(b"<!DOCTYPE roblox [<!ENTITY x 'boom'>]><roblox/>"),
            Err("unsupported_container")
        );
        let deep = format!("{}{}", "<x>".repeat(129), "</x>".repeat(129));
        assert_eq!(validate_xml(deep.as_bytes()), Err("pose_limit"));
        let nodes = format!("<roblox>{}</roblox>", "<Item/>".repeat(MAX_NODES + 1));
        assert_eq!(validate_xml(nodes.as_bytes()), Err("instance_limit"));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&vec![b'x'; MAX_INPUT + 1]).unwrap();
        assert_eq!(decode(&encoder.finish().unwrap()), Err("expansion_limit"));
        assert_eq!(decode(&[0x1f, 0x8b, 0]), Err("invalid_compression"));
    }

    fn decode_authored(builder: InstanceBuilder) -> Result<Value, &'static str> {
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(builder));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        let plain = decode(&bytes);
        // Read by the lean reader, with what rbx_binary's tree gives.
        assert!(lean::read(&bytes).is_some());
        let reference = rbx_binary::from_reader(&bytes[..])
            .map_err(|_| "model_decode_failed")
            .and_then(|dom| decode_dom(&dom, &mut None));
        assert_eq!(plain, reference);
        // Packed rows expand to the same clip; the plain length is exact.
        match (&plain, decode_packed(&bytes)) {
            (Ok(plain), Ok((clip, len))) => {
                assert_eq!(packed::expand(&clip).as_ref(), Some(plain));
                assert_eq!(len, packed::encoded_len(plain));
                assert_eq!(packed::pack(plain), Some((clip, len)));
            }
            (Err(a), Err(b)) => assert_eq!(a, &b),
            (a, b) => panic!("{a:?} {b:?}"),
        }
        plain
    }

    #[test]
    fn editor_leftovers_and_empty_sequences_load_like_roblox() {
        // rbxassetid://122257458498464 (MM2 "Groovy idle"): an IntValue "Null" under the
        // HumanoidRootPart Pose. Roblox loads it (Length 3), ignoring the IntValue.
        let frame = |time: f32| {
            InstanceBuilder::new("Keyframe")
                .with_property("Time", time)
                .with_child(
                    InstanceBuilder::new("Pose")
                        .with_name("HumanoidRootPart")
                        .with_child(InstanceBuilder::new("IntValue").with_name("Null"))
                        .with_child(
                            InstanceBuilder::new("Pose")
                                .with_name("Torso")
                                .with_child(InstanceBuilder::new("Folder").with_name("Extra")),
                        ),
                )
                .with_child(InstanceBuilder::new("StringValue"))
        };
        let clip = decode_authored(
            InstanceBuilder::new("KeyframeSequence")
                .with_child(frame(0.0))
                .with_child(frame(3.0))
                .with_child(InstanceBuilder::new("Configuration")),
        )
        .unwrap();
        assert_eq!(clip["length"], 3.0);
        assert_eq!(clip["keyframes"].as_array().unwrap().len(), 2);
        let paths: Vec<_> = clip["keyframes"][0]["poses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pose| pose["path"].clone())
            .collect();
        assert_eq!(paths, [json!(["HumanoidRootPart"]), json!(["HumanoidRootPart", "Torso"])]);
        // rbxassetid://14618196485: only AnimationRigData, no Keyframe. Roblox loads a
        // zero-length, non-looping track that plays without error.
        let empty = decode_authored(
            InstanceBuilder::new("KeyframeSequence")
                .with_property("Loop", false)
                .with_child(InstanceBuilder::new("AnimationRigData")),
        )
        .unwrap();
        assert_eq!(empty["length"], 0.0);
        assert_eq!(empty["looped"], false);
        assert!(empty["keyframes"].as_array().unwrap().is_empty());
    }

    #[test]
    fn authored_body_clip_can_exceed_twenty_thousand_pose_samples() {
        let mut sequence = InstanceBuilder::new("KeyframeSequence");
        for time in 0..210 {
            let mut frame =
                InstanceBuilder::new("Keyframe").with_property("Time", time as f32 / 30.0);
            for channel in 0..100 {
                frame = frame
                    .with_child(InstanceBuilder::new("Pose").with_name(format!("Joint{channel}")));
            }
            sequence = sequence.with_child(frame);
        }
        let clip = decode_authored(sequence).unwrap();
        assert_eq!(
            clip["keyframes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["poses"].as_array().unwrap().len())
                .sum::<usize>(),
            21_000
        );
        let pose = &clip["keyframes"][0]["poses"][0];
        assert!(pose.get("weight").is_none());
        assert!(pose.get("easing_style").is_none());
        assert!(pose.get("easing_direction").is_none());
    }

    #[test]
    fn facial_channels_preserve_values_paths_weights_and_easing() {
        let channels = InstanceBuilder::new("Folder")
            .with_name("FaceControls")
            .with_child(
                InstanceBuilder::new("NumberPose")
                    .with_name("JawDrop")
                    .with_property("Value", 1.25f64)
                    .with_property("Weight", 0.5f32)
                    .with_property("EasingStyle", Enum::from_u32(1))
                    .with_property("EasingDirection", Enum::from_u32(2)),
            )
            .with_child(InstanceBuilder::new("NumberPose").with_name("LeftEyeClosed"));
        let head = InstanceBuilder::new("Pose")
            .with_name("Head")
            .with_child(channels);
        let root = InstanceBuilder::new("Pose")
            .with_name("HumanoidRootPart")
            .with_child(head);
        let frame = InstanceBuilder::new("Keyframe")
            .with_property("Time", 0.25f32)
            .with_child(root);
        let clip = InstanceBuilder::new("KeyframeSequence").with_child(frame);
        let out = decode_authored(clip).unwrap();
        let frame = &out["keyframes"][0];
        assert_eq!(frame["poses"].as_array().unwrap().len(), 2);
        let samples = frame["number_poses"].as_array().unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(
            samples[0]["path"],
            json!(["HumanoidRootPart", "Head", "FaceControls", "JawDrop"])
        );
        assert_eq!(samples[0]["value"], 1.25);
        assert_eq!(samples[0]["weight"], 0.5);
        assert_eq!(samples[0]["easing_style"], 1);
        assert_eq!(samples[0]["easing_direction"], 2);
        assert_eq!(samples[1]["value"], 0.0);
    }

    #[test]
    fn facial_channels_reject_nested_unknown_and_nonfinite_data() {
        for child in [
            InstanceBuilder::new("NumberPose").with_child(InstanceBuilder::new("NumberPose")),
            InstanceBuilder::new("StringValue"),
        ] {
            let clip = InstanceBuilder::new("KeyframeSequence").with_child(
                InstanceBuilder::new("Keyframe").with_child(
                    InstanceBuilder::new("Pose").with_name("Head").with_child(
                        InstanceBuilder::new("Folder")
                            .with_name("FaceControls")
                            .with_child(child),
                    ),
                ),
            );
            assert_eq!(
                decode_authored(clip),
                Err("unsupported_face_controls_child")
            );
        }
        let clip = InstanceBuilder::new("KeyframeSequence").with_child(
            InstanceBuilder::new("Keyframe").with_child(
                InstanceBuilder::new("Pose").with_name("Head").with_child(
                    InstanceBuilder::new("Folder")
                        .with_name("FaceControls")
                        .with_child(
                            InstanceBuilder::new("NumberPose")
                                .with_property("Value", f64::INFINITY),
                        ),
                ),
            ),
        );
        assert_eq!(decode_authored(clip), Err("nonfinite_property"));
    }

    #[test]
    fn authored_clip_preserves_pose_timing_marker_and_priority() {
        let clip = InstanceBuilder::new("KeyframeSequence")
            .with_property("Loop", false)
            .with_property("Priority", Enum::from_u32(2))
            .with_child(
                InstanceBuilder::new("Keyframe")
                    .with_property("Time", 0.75f32)
                    .with_child(
                        InstanceBuilder::new("Pose")
                            .with_name("Root")
                            .with_property(
                                "CFrame",
                                CFrame::new(
                                    Vector3::new(1.0, 2.0, 3.0),
                                    Matrix3::new(
                                        Vector3::new(0.0, -1.0, 0.0),
                                        Vector3::new(1.0, 0.0, 0.0),
                                        Vector3::new(0.0, 0.0, 1.0),
                                    ),
                                ),
                            ),
                    )
                    .with_child(
                        InstanceBuilder::new("KeyframeMarker")
                            .with_name("Step")
                            .with_property("Value", "left"),
                    ),
            )
            .with_child(InstanceBuilder::new("Keyframe").with_property("Time", 0.0f32))
            .with_child(
                InstanceBuilder::new("AnimationRigData")
                    .with_property("label", BinaryString::from(vec![0, 255, 1])),
            );
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(clip));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        let out = decode(&bytes).unwrap();
        assert_eq!(out["length"], 0.75);
        assert_eq!(out["looped"], false);
        assert_eq!(out["priority"], 2);
        assert_eq!(out["keyframes"][0]["time"], 0.0);
        assert_eq!(
            out["keyframes"][1]["poses"][0]["position"],
            json!([1.0, 2.0, 3.0])
        );
        assert_eq!(
            out["keyframes"][1]["poses"][0]["rotation"],
            json!([0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0])
        );
        assert_eq!(out["keyframes"][1]["markers"][0]["value"], "left");
        assert_eq!(out["rig_data"][0]["fields"]["label"]["bytes_hex"], "00ff01");
        assert_eq!(out["rig_data"][0]["interpreted"], false);
    }

    #[test]
    fn rejects_truncated_or_excessive_chunk_before_dom_decode() {
        assert!(decode(b"not a model").is_err());
        let mut bytes = b"<roblox!\x89\xff\r\n\x1a\n\0\0".to_vec();
        bytes.resize(48, 0);
        bytes[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(validate_container(&bytes), Err("expansion_limit"));
        bytes[40..44].copy_from_slice(&40u32.to_le_bytes());
        assert_eq!(validate_container(&bytes), Err("truncated_chunk"));
    }

    #[test]
    fn lean_readers_omit_nonserialized_pose_mask_weight_in_binary_and_xml() {
        let clip = InstanceBuilder::new("KeyframeSequence").with_child(
            InstanceBuilder::new("Keyframe")
                .with_property("Time", 0.5f32)
                .with_child(
                    InstanceBuilder::new("Pose")
                        .with_name("Root")
                        .with_property("Weight", 0.5f32)
                        .with_property("MaskWeight", 0.25f32),
                ),
        );
        let binary_out = decode_authored(clip).unwrap();
        let binary_pose = &binary_out["keyframes"][0]["poses"][0];
        assert_eq!(binary_pose["weight"], 0.5);
        assert!(binary_pose.get("mask_weight").is_none());

        let xml = br#"<roblox version="4">
<Item class="KeyframeSequence" referent="seq">
<Properties><string name="Name">MaskWeightXml</string></Properties>
<Item class="Keyframe" referent="kf">
<Properties><float name="Time">0.5</float></Properties>
<Item class="Pose" referent="pose">
<Properties><string name="Name">Root</string><float name="Weight">0.5</float><float name="MaskWeight">0.25</float></Properties>
</Item></Item></Item></roblox>"#;
        let tree = lean::read_xml(xml).unwrap();
        let reference = decode_dom(&rbx_xml::from_reader_default(&xml[..]).unwrap(), &mut None).unwrap();
        let xml_out = decode(xml).unwrap();
        assert_eq!(decode_dom(&tree, &mut None).unwrap(), reference);
        assert_eq!(xml_out, reference);
        let xml_pose = &xml_out["keyframes"][0]["poses"][0];
        assert_eq!(xml_pose["weight"], 0.5);
        assert!(xml_pose.get("mask_weight").is_none());

        let (packed_clip, len) = decode_packed(xml).unwrap();
        assert_eq!(packed::expand(&packed_clip).unwrap(), xml_out);
        assert_eq!(len, packed::encoded_len(&xml_out));
    }
}
