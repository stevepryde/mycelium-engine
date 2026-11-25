//! Component and event payload values, and the types that constrain them.

use std::fmt;

use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};
use serde_json::Value as Json;

use crate::ron::{self, Kind, Node};

/// Deepest `List(List(..))` nesting a declaration may use.
pub(crate) const MAX_TYPE_DEPTH: u32 = 8;

/// An entity's identity. Never reused within a world. Scripts see it as an
/// integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntityId(pub u64);

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A player's number: 1 for the local player of a standalone world, and on
/// a server the lowest number free when the player joined. Scripts see it
/// as an integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlayerId(pub u32);

impl fmt::Display for PlayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// One field value. In JSON, vectors have named coordinates and entity
/// references are ids or `null`.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Vec2(f64, f64),
    Vec3(f64, f64, f64),
    /// A reference to an entity, or none. It may name an entity that has
    /// since been removed.
    Entity(Option<EntityId>),
    List(Vec<Value>),
}

impl Value {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Float(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_vec2(&self) -> Option<(f64, f64)> {
        match self {
            Value::Vec2(x, y) => Some((*x, *y)),
            _ => None,
        }
    }

    pub fn as_vec3(&self) -> Option<(f64, f64, f64)> {
        match self {
            Value::Vec3(x, y, z) => Some((*x, *y, *z)),
            _ => None,
        }
    }

    pub fn as_entity(&self) -> Option<EntityId> {
        match self {
            Value::Entity(value) => *value,
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(items) => Some(items),
            _ => None,
        }
    }

    /// Roughly the bytes this value holds, with what its text and lists
    /// own.
    pub(crate) fn bytes(&self) -> usize {
        size_of::<Value>()
            + match self {
                Value::Str(text) => text.len(),
                Value::List(items) => items.iter().map(Value::bytes).sum(),
                _ => 0,
            }
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int(value) => serializer.serialize_i64(*value),
            Value::Float(value) => serializer.serialize_f64(*value),
            Value::Str(value) => serializer.serialize_str(value),
            Value::Vec2(x, y) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("x", x)?;
                map.serialize_entry("y", y)?;
                map.end()
            }
            Value::Vec3(x, y, z) => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("x", x)?;
                map.serialize_entry("y", y)?;
                map.serialize_entry("z", z)?;
                map.end()
            }
            Value::Entity(value) => value.serialize(serializer),
            Value::List(items) => items.serialize(serializer),
        }
    }
}

/// The type of a declared field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum FieldType {
    Bool,
    Int,
    /// Accepts an integer where a float is expected.
    Float,
    Str,
    Vec2,
    Vec3,
    Entity,
    List(Box<FieldType>),
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FieldType::Bool => f.write_str("Bool"),
            FieldType::Int => f.write_str("Int"),
            FieldType::Float => f.write_str("Float"),
            FieldType::Str => f.write_str("Str"),
            FieldType::Vec2 => f.write_str("Vec2"),
            FieldType::Vec3 => f.write_str("Vec3"),
            FieldType::Entity => f.write_str("Entity"),
            FieldType::List(item) => write!(f, "List({item})"),
        }
    }
}

impl FieldType {
    /// The default when a declaration gives none.
    pub fn zero(&self) -> Value {
        match self {
            FieldType::Bool => Value::Bool(false),
            FieldType::Int => Value::Int(0),
            FieldType::Float => Value::Float(0.0),
            FieldType::Str => Value::Str(String::new()),
            FieldType::Vec2 => Value::Vec2(0.0, 0.0),
            FieldType::Vec3 => Value::Vec3(0.0, 0.0, 0.0),
            FieldType::Entity => Value::Entity(None),
            FieldType::List(_) => Value::List(Vec::new()),
        }
    }

    /// Check `value` against this type, widening an integer to a float where
    /// a float is expected. Non-finite floats are rejected: they do not
    /// survive JSON and poison every sum they touch.
    pub fn check(&self, value: Value) -> Result<Value, String> {
        match (self, value) {
            // Ids start at 1, and a snapshot reads an entity back as one.
            (FieldType::Entity, Value::Entity(Some(EntityId(0)))) => {
                Err("expected an entity id, which is 1 or more, or none".to_string())
            }
            (FieldType::Bool, value @ Value::Bool(_))
            | (FieldType::Int, value @ Value::Int(_))
            | (FieldType::Str, value @ Value::Str(_))
            | (FieldType::Entity, value @ Value::Entity(_)) => Ok(value),
            (FieldType::Float, Value::Int(value)) => Ok(Value::Float(value as f64)),
            (FieldType::Float, Value::Float(value)) if value.is_finite() => Ok(Value::Float(value)),
            (FieldType::Vec2, Value::Vec2(x, y)) if x.is_finite() && y.is_finite() => {
                Ok(Value::Vec2(x, y))
            }
            (FieldType::Vec3, Value::Vec3(x, y, z))
                if x.is_finite() && y.is_finite() && z.is_finite() =>
            {
                Ok(Value::Vec3(x, y, z))
            }
            (FieldType::Float, Value::Float(_))
            | (FieldType::Vec2, Value::Vec2(..))
            | (FieldType::Vec3, Value::Vec3(..)) => Err(format!("expected a finite {self}")),
            (FieldType::List(item), Value::List(values)) => values
                .into_iter()
                .map(|value| item.check(value))
                .collect::<Result<_, _>>()
                .map(Value::List),
            (_, value) => Err(format!("expected {self}, found {}", type_name(&value))),
        }
    }

    /// Read JSON using the declared type. Entity IDs must fit a positive Nybl integer.
    pub(crate) fn value_from_json(&self, json: &Json) -> Result<Value, String> {
        let number = |json: &Json| json.as_f64();
        let read = match (self, json) {
            (FieldType::Bool, Json::Bool(value)) => Some(Value::Bool(*value)),
            (FieldType::Int, json) => json.as_i64().map(Value::Int),
            (FieldType::Float, json) => number(json).map(Value::Float),
            (FieldType::Str, Json::String(value)) => Some(Value::Str(value.clone())),
            (FieldType::Vec2, Json::Object(map)) if map.len() == 2 => map
                .get("x")
                .and_then(number)
                .zip(map.get("y").and_then(number))
                .map(|(x, y)| Value::Vec2(x, y)),
            (FieldType::Vec3, Json::Object(map)) if map.len() == 3 => {
                match (
                    map.get("x").and_then(number),
                    map.get("y").and_then(number),
                    map.get("z").and_then(number),
                ) {
                    (Some(x), Some(y), Some(z)) => Some(Value::Vec3(x, y, z)),
                    _ => None,
                }
            }
            (FieldType::Entity, Json::Null) => Some(Value::Entity(None)),
            (FieldType::Entity, json) => json
                .as_i64()
                .filter(|id| *id > 0)
                .map(|id| Value::Entity(Some(EntityId(id as u64)))),
            (FieldType::List(item), Json::Array(items)) => {
                return items
                    .iter()
                    .map(|json| item.value_from_json(json))
                    .collect::<Result<_, _>>()
                    .map(Value::List);
            }
            _ => None,
        };
        match read {
            Some(value) => self.check(value),
            None => Err(format!("expected {self}, found {json}")),
        }
    }

    /// Read a type written in RON: `Int`, `List(Vec2)`.
    pub(crate) fn from_ron(node: &Node) -> Result<Self, ron::Error> {
        Self::from_ron_at(node, 0)
    }

    fn from_ron_at(node: &Node, depth: u32) -> Result<Self, ron::Error> {
        let unknown = || {
            node.error(
                "expected a type: Bool, Int, Float, Str, Vec2, Vec3, Entity or List(<type>)"
                    .to_string(),
            )
        };
        match &node.kind {
            Kind::Ident(name) => match name.as_str() {
                "Bool" => Ok(FieldType::Bool),
                "Int" => Ok(FieldType::Int),
                "Float" => Ok(FieldType::Float),
                "Str" => Ok(FieldType::Str),
                "Vec2" => Ok(FieldType::Vec2),
                "Vec3" => Ok(FieldType::Vec3),
                "Entity" => Ok(FieldType::Entity),
                _ => Err(unknown()),
            },
            Kind::Tuple(Some(name), items) if name == "List" && items.len() == 1 => {
                if depth >= MAX_TYPE_DEPTH {
                    return Err(node.error(format!(
                        "lists are nested deeper than {MAX_TYPE_DEPTH} levels"
                    )));
                }
                Ok(FieldType::List(Box::new(Self::from_ron_at(
                    &items[0],
                    depth + 1,
                )?)))
            }
            _ => Err(unknown()),
        }
    }

    /// Read a value of this type written in RON. The error carries the line
    /// of the value that does not fit.
    pub(crate) fn value_from_ron(&self, node: &Node) -> Result<Value, ron::Error> {
        let mismatch = || {
            node.error(format!(
                "expected {}, found {}",
                self.written(),
                node.describe()
            ))
        };
        let number = |item: &Node| match item.kind {
            Kind::Float(value) => Ok(value),
            Kind::Int(value) => Ok(value as f64),
            _ => Err(mismatch()),
        };
        match (self, &node.kind) {
            (FieldType::Bool, Kind::Bool(value)) => Ok(Value::Bool(*value)),
            (FieldType::Int, Kind::Int(value)) => Ok(Value::Int(*value)),
            (FieldType::Float, Kind::Float(value)) => Ok(Value::Float(*value)),
            (FieldType::Float, Kind::Int(value)) => Ok(Value::Float(*value as f64)),
            (FieldType::Str, Kind::Str(value)) => Ok(Value::Str(value.clone())),
            (FieldType::Vec2, Kind::Tuple(None, items)) if items.len() == 2 => {
                Ok(Value::Vec2(number(&items[0])?, number(&items[1])?))
            }
            (FieldType::Vec3, Kind::Tuple(None, items)) if items.len() == 3 => Ok(Value::Vec3(
                number(&items[0])?,
                number(&items[1])?,
                number(&items[2])?,
            )),
            (FieldType::Entity, Kind::Ident(name)) if name == "None" => Ok(Value::Entity(None)),
            (FieldType::List(item), Kind::List(nodes)) => nodes
                .iter()
                .map(|node| item.value_from_ron(node))
                .collect::<Result<_, _>>()
                .map(Value::List),
            _ => Err(mismatch()),
        }
    }

    /// How a value of this type is written in RON, for error messages.
    fn written(&self) -> String {
        match self {
            FieldType::Bool => "a Bool (`true` or `false`)".into(),
            FieldType::Int => "an Int".into(),
            FieldType::Float => "a Float".into(),
            FieldType::Str => "a Str (a string)".into(),
            FieldType::Vec2 => "a Vec2 (`(x, y)`)".into(),
            FieldType::Vec3 => "a Vec3 (`(x, y, z)`)".into(),
            FieldType::Entity => "an Entity (only `None` can be written in a file)".into(),
            FieldType::List(item) => format!("a List({item}) (`[..]`)"),
        }
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "Bool",
        Value::Int(_) => "Int",
        Value::Float(_) => "Float",
        Value::Str(_) => "Str",
        Value::Vec2(..) => "Vec2",
        Value::Vec3(..) => "Vec3",
        Value::Entity(_) => "Entity",
        Value::List(_) => "List",
    }
}
