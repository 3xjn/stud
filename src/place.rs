use crate::{
    project::{self, Node, Project},
    Result,
};
use rbx_dom_weak::{
    types::{
        Attributes, CFrame, Color3, Content, ContentId, Enum, Matrix3, UDim, UDim2, Variant,
        VariantType, Vector2, Vector3,
    },
    InstanceBuilder, WeakDom,
};
use rbx_reflection::{DataType, PropertyDescriptor, PropertyKind, ReflectionDatabase};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Binary,
    Xml,
}

impl Format {
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("rbxl") {
            Some(Self::Binary)
        } else if extension.eq_ignore_ascii_case("rbxlx") {
            Some(Self::Xml)
        } else {
            None
        }
    }

    pub(crate) fn content_type(self) -> &'static str {
        match self {
            Self::Binary => "application/octet-stream",
            Self::Xml => "application/xml",
        }
    }

    pub(crate) fn count_instances(self, bytes: &[u8]) -> Option<usize> {
        rbx_reflection_database::get().ok()?;
        let dom = match self {
            Self::Binary => rbx_binary::from_reader(bytes).ok()?,
            Self::Xml => rbx_xml::from_reader_default(bytes).ok()?,
        };
        Some(dom.descendants().count() - 1)
    }
}

#[derive(Serialize)]
pub(crate) struct BuildResult {
    pub path: PathBuf,
    pub instances: usize,
    pub bytes: usize,
    pub elapsed_ms: u128,
}

pub(crate) fn build(target: &Path, output: &Path) -> Result<BuildResult> {
    let start = Instant::now();
    let format = Format::from_path(output).ok_or("build output must end in .rbxl or .rbxlx")?;
    let project = project::load(target)?;
    let (bytes, instances) = encode(&project, format)?;
    fs::write(output, &bytes).map_err(|error| format!("{}: {error}", output.display()))?;
    Ok(BuildResult {
        path: output.to_path_buf(),
        instances,
        bytes: bytes.len(),
        elapsed_ms: start.elapsed().as_millis(),
    })
}

pub(crate) fn encode(project: &Project, format: Format) -> Result<(Vec<u8>, usize)> {
    let database = rbx_reflection_database::get()?;
    let dom = to_dom(project, database)?;
    // The DataModel is implicit in place files. Serialize its children as the roots.
    let roots = dom.root().children();
    let mut bytes = Vec::new();
    match format {
        Format::Binary => rbx_binary::Serializer::new()
            .reflection_database(database)
            .serialize(&mut bytes, &dom, roots)?,
        Format::Xml => rbx_xml::to_writer(
            &mut bytes,
            &dom,
            roots,
            rbx_xml::EncodeOptions::new()
                .reflection_database(database)
                .property_behavior(rbx_xml::EncodePropertyBehavior::WriteUnknown),
        )?,
    }
    Ok((bytes, dom.descendants().count() - 1))
}

fn to_dom(project: &Project, database: &ReflectionDatabase<'_>) -> Result<WeakDom> {
    let mut nodes = project.nodes.iter().peekable();
    let mut root = InstanceBuilder::new("DataModel");
    if let Some(node) = nodes.next_if(|node| node.path.is_empty()) {
        root = apply_properties(root, "DataModel", node, database)?;
    }
    let mut dom = WeakDom::new(root);
    let mut referents = HashMap::new();
    referents.insert(&[][..], dom.root_ref());
    for node in nodes {
        let (name, parent_path) = node.path.split_last().ok_or("duplicate DataModel root")?;
        let parent = *referents
            .get(parent_path)
            .ok_or_else(|| format!("{}: missing parent instance", node.key()))?;
        let builder = InstanceBuilder::new(&node.class).with_name(name);
        let builder = apply_properties(builder, &node.class, node, database)?;
        referents.insert(node.path.as_slice(), dom.insert(parent, builder));
    }
    Ok(dom)
}

fn descriptor<'a>(
    database: &'a ReflectionDatabase<'a>,
    class: &str,
    name: &str,
) -> Option<&'a PropertyDescriptor<'a>> {
    let class = database.classes.get(class)?;
    let find = |name| {
        database
            .superclasses_iter(class)
            .find_map(|c| c.properties.get(name))
    };
    let property = find(name)?;
    if let PropertyKind::Alias { alias_for } = property.kind {
        return find(alias_for).or(Some(property));
    }
    Some(property)
}

fn apply_properties(
    mut builder: InstanceBuilder,
    class: &str,
    node: &Node,
    database: &ReflectionDatabase<'_>,
) -> Result<InstanceBuilder> {
    for (name, value) in &node.properties {
        let property = descriptor(database, class, name);
        let name = property.map_or(name.as_str(), |p| p.name);
        let converted = match property.map(|p| &p.data_type) {
            Some(DataType::Enum(kind)) => enum_value(database, Some(kind), value),
            Some(DataType::Value(kind)) => typed_value(*kind, value),
            _ if enum_text(value).is_some() => enum_value(database, None, value),
            _ => inferred_value(value),
        }
        .ok_or_else(|| {
            format!(
                "{} ({class}): invalid or unsupported value for {name}",
                node.key()
            )
        })?;
        if let ("Name", Variant::String(value)) = (name, &converted) {
            builder = builder.with_name(value);
        } else {
            builder = builder.with_property(name, converted);
        }
    }
    for (name, &value) in &node.serialized_enums {
        let name = descriptor(database, class, name).map_or(name.as_str(), |p| p.name);
        builder = builder.with_property(name, Variant::Enum(Enum::from_u32(value)));
    }
    if let Some(source) = &node.source {
        builder = builder.with_property("Source", Variant::String(source.clone()));
    }
    let mut attributes = Attributes::new();
    for (name, value) in &node.attributes {
        if !value.is_null() {
            let value = inferred_value(value)
                .ok_or_else(|| format!("{}: unsupported attribute {name}", node.key()))?;
            attributes.insert(name.clone(), value);
        }
    }
    if !attributes.is_empty() {
        builder = builder.with_property("Attributes", Variant::Attributes(attributes));
    }
    Ok(builder)
}

fn enum_text(value: &Value) -> Option<(&str, &str)> {
    value
        .as_str()
        .or_else(|| value.get("Enum")?.as_str())?
        .strip_prefix("Enum.")?
        .split_once('.')
}

fn enum_value(
    database: &ReflectionDatabase<'_>,
    kind: Option<&str>,
    value: &Value,
) -> Option<Variant> {
    let (enum_name, item) = if let Some((qualified, item)) = enum_text(value) {
        if kind.is_some_and(|kind| kind != qualified) {
            return None;
        }
        (qualified, item)
    } else {
        (
            kind?,
            value.as_str().or_else(|| value.get("Enum")?.as_str())?,
        )
    };
    let number = *database.enums.get(enum_name)?.items.get(item)?;
    Some(Variant::Enum(Enum::from_u32(number)))
}

fn float(value: &Value) -> Option<f32> {
    let number = value.as_f64()? as f32;
    number.is_finite().then_some(number)
}

fn int32(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?).ok()
}

fn typed_value(kind: VariantType, value: &Value) -> Option<Variant> {
    Some(match kind {
        VariantType::Bool => Variant::Bool(value.as_bool()?),
        VariantType::Int32 => Variant::Int32(int32(value)?),
        VariantType::Int64 => Variant::Int64(value.as_i64()?),
        VariantType::Float32 => Variant::Float32(float(value)?),
        VariantType::Float64 => Variant::Float64(value.as_f64()?),
        VariantType::String => Variant::String(value.as_str()?.to_owned()),
        VariantType::Content => {
            let uri = value.as_str()?;
            Variant::Content(if uri.is_empty() {
                Content::none()
            } else {
                Content::from_uri(uri)
            })
        }
        VariantType::ContentId => Variant::ContentId(ContentId::from(value.as_str()?)),
        _ => geometry(kind, value.as_array()?)?,
    })
}

fn geometry(kind: VariantType, components: &[Value]) -> Option<Variant> {
    let vector = |x, y, z| Some(Vector3::new(float(x)?, float(y)?, float(z)?));
    Some(match (kind, components) {
        (VariantType::Vector2, [x, y]) => Variant::Vector2(Vector2::new(float(x)?, float(y)?)),
        (VariantType::Vector3, [x, y, z]) => Variant::Vector3(vector(x, y, z)?),
        (VariantType::Color3, [r, g, b]) => {
            Variant::Color3(Color3::new(float(r)?, float(g)?, float(b)?))
        }
        (VariantType::UDim, [scale, offset]) => {
            Variant::UDim(UDim::new(float(scale)?, int32(offset)?))
        }
        (VariantType::UDim2, [xs, xo, ys, yo]) => Variant::UDim2(UDim2::new(
            UDim::new(float(xs)?, int32(xo)?),
            UDim::new(float(ys)?, int32(yo)?),
        )),
        (VariantType::CFrame, [x, y, z]) => {
            Variant::CFrame(CFrame::new(vector(x, y, z)?, Matrix3::identity()))
        }
        (VariantType::CFrame, [x, y, z, r00, r01, r02, r10, r11, r12, r20, r21, r22]) => {
            Variant::CFrame(CFrame::new(
                vector(x, y, z)?,
                Matrix3::new(
                    vector(r00, r01, r02)?,
                    vector(r10, r11, r12)?,
                    vector(r20, r21, r22)?,
                ),
            ))
        }
        _ => return None,
    })
}

fn inferred_value(value: &Value) -> Option<Variant> {
    Some(match value {
        Value::Bool(value) => Variant::Bool(*value),
        Value::String(value) => Variant::String(value.clone()),
        Value::Number(value) => Variant::Float64(value.as_f64()?),
        Value::Array(values) => {
            let kind = match values.len() {
                2 => VariantType::Vector2,
                3 => VariantType::Vector3,
                4 => VariantType::UDim2,
                12 => VariantType::CFrame,
                _ => return None,
            };
            geometry(kind, values)?
        }
        _ => return None,
    })
}
