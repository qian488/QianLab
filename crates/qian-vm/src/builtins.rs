use super::{Value, ValueType, VmError};
use alloc::string::ToString;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Builtin {
    Len,
    Push,
    Keys,
    Has,
    Set,
    Str,
    Type,
    Abs,
    Min,
    Max,
    SetAt,
    Clock,
    Buttons,
    Frame,
    Save,
    Load,
}

impl Builtin {
    const ALL: [Self; 16] = [
        Self::Len,
        Self::Push,
        Self::Keys,
        Self::Has,
        Self::Set,
        Self::Str,
        Self::Type,
        Self::Abs,
        Self::Min,
        Self::Max,
        Self::SetAt,
        Self::Clock,
        Self::Buttons,
        Self::Frame,
        Self::Save,
        Self::Load,
    ];

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|function| function.name() == name)
    }

    pub(super) fn decode(tag: u8) -> Option<Self> {
        Self::ALL.get(usize::from(tag)).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Len => "len",
            Self::Push => "push",
            Self::Keys => "keys",
            Self::Has => "has",
            Self::Set => "set",
            Self::Str => "str",
            Self::Type => "type",
            Self::Abs => "abs",
            Self::Min => "min",
            Self::Max => "max",
            Self::SetAt => "set_at",
            Self::Clock => "clock",
            Self::Buttons => "buttons",
            Self::Frame => "frame",
            Self::Save => "save",
            Self::Load => "load",
        }
    }

    pub fn arguments(self) -> &'static [&'static [ValueType]] {
        use ValueType::*;
        match self {
            Self::Len => &[&[String, Array, Object]],
            Self::Push => &[&[Array], &[]],
            Self::Keys => &[&[Object]],
            Self::Has => &[&[Object], &[String]],
            Self::Set => &[&[Object], &[String], &[]],
            Self::SetAt => &[&[Array], &[Number], &[]],
            Self::Str | Self::Type => &[&[]],
            Self::Abs | Self::Load => &[&[Number]],
            Self::Min | Self::Max | Self::Save => &[&[Number], &[Number]],
            Self::Clock | Self::Buttons | Self::Frame => &[],
        }
    }

    pub fn result(self) -> ValueType {
        use ValueType::*;
        match self {
            Self::Len
            | Self::Abs
            | Self::Min
            | Self::Max
            | Self::Clock
            | Self::Buttons
            | Self::Frame
            | Self::Save
            | Self::Load => Number,
            Self::Push | Self::Keys | Self::SetAt => Array,
            Self::Has => Bool,
            Self::Set => Object,
            Self::Str | Self::Type => String,
        }
    }

    pub(super) fn run(
        self,
        mut arguments: Vec<Value>,
        instructions: usize,
        buttons: u8,
        frame: i64,
        save_slots: &mut [i64; super::SAVE_SLOTS],
    ) -> Result<Value, VmError> {
        match (self, arguments.as_mut_slice()) {
            (Self::Len, [value]) => {
                let length = match value {
                    Value::Array(array) => array.len(),
                    Value::Object(object) => object.len(),
                    Value::String(text) => text.chars().count(),
                    _ => return Err(self.type_error()),
                };
                Ok(Value::Number(length as i64))
            }
            (Self::Push, [Value::Array(array), value]) => {
                Arc::make_mut(array).push(core::mem::replace(value, Value::Null));
                Ok(Value::Array(Arc::clone(array)))
            }
            (Self::Keys, [Value::Object(object)]) => {
                let keys = object.keys().cloned().map(Value::String).collect();
                Ok(Value::Array(Arc::new(keys)))
            }
            (Self::Has, [Value::Object(object), Value::String(key)]) => {
                Ok(Value::Bool(object.contains_key(key)))
            }
            (Self::Set, [Value::Object(object), Value::String(key), value]) => {
                Arc::make_mut(object)
                    .insert(core::mem::take(key), core::mem::replace(value, Value::Null));
                Ok(Value::Object(Arc::clone(object)))
            }
            (Self::SetAt, [Value::Array(array), Value::Number(index), value]) => {
                let offset = usize::try_from(*index)
                    .ok()
                    .filter(|offset| *offset < array.len())
                    .ok_or_else(|| VmError(format!("array index {index} out of bounds")))?;
                Arc::make_mut(array)[offset] = core::mem::replace(value, Value::Null);
                Ok(Value::Array(Arc::clone(array)))
            }
            (Self::Str, [value]) => Ok(Value::String(value.to_string())),
            (Self::Type, [value]) => Ok(Value::String(value.kind().to_string())),
            (Self::Abs, [Value::Number(number)]) => number
                .checked_abs()
                .map(Value::Number)
                .ok_or_else(|| VmError("integer overflow".into())),
            (Self::Min, [Value::Number(left), Value::Number(right)]) => {
                Ok(Value::Number((*left).min(*right)))
            }
            (Self::Max, [Value::Number(left), Value::Number(right)]) => {
                Ok(Value::Number((*left).max(*right)))
            }
            (Self::Clock, []) => Ok(Value::Number(
                i64::try_from(instructions).unwrap_or(i64::MAX),
            )),
            (Self::Buttons, []) => Ok(Value::Number(i64::from(buttons))),
            (Self::Frame, []) => Ok(Value::Number(frame)),
            (Self::Save, [Value::Number(slot), Value::Number(value)]) => {
                let index = usize::try_from(*slot)
                    .ok()
                    .filter(|index| *index < save_slots.len())
                    .ok_or_else(|| {
                        VmError(format!(
                            "save slot must be an integer in 0..{}",
                            save_slots.len() - 1
                        ))
                    })?;
                save_slots[index] = *value;
                Ok(Value::Number(*value))
            }
            (Self::Load, [Value::Number(slot)]) => {
                let index = usize::try_from(*slot)
                    .ok()
                    .filter(|index| *index < save_slots.len())
                    .ok_or_else(|| {
                        VmError(format!(
                            "save slot must be an integer in 0..{}",
                            save_slots.len() - 1
                        ))
                    })?;
                Ok(Value::Number(save_slots[index]))
            }
            _ => Err(self.type_error()),
        }
    }

    fn type_error(self) -> VmError {
        let arguments = self
            .arguments()
            .iter()
            .map(|types| {
                if types.is_empty() {
                    "any".into()
                } else {
                    types
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" or ")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        VmError(format!("{} expects ({arguments})", self.name()))
    }
}
