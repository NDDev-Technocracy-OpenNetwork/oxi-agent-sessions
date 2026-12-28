//! On this wire records and events must be objects, with plain string labels.
//! Serde's general-purpose derives can also accept positional sequences and
//! externally tagged unit variants. Keep the input map intact so duplicate
//! fields reach the derived duplicate-key checks.

use super::{Actor, Delivery, Event, Record};
use serde::de::{IntoDeserializer, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer};
use std::fmt;

pub(super) fn label<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(input)?.into_deserializer())
}

#[derive(Deserialize)]
#[serde(
    remote = "Record",
    tag = "type",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Named {
    Event {
        #[serde(deserialize_with = "event")]
        event: Box<Event>,
    },
    Witness {
        id: String,
        #[serde(deserialize_with = "label")]
        actor: Actor,
        #[serde(deserialize_with = "label")]
        delivery: Delivery,
        seen: u64,
    },
    Withdraw {
        id: String,
    },
}

struct RecordObject;

impl<'de> Visitor<'de> for RecordObject {
    type Value = Record;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a named record")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Record, M::Error> {
        Named::deserialize(MapAccessDeserializer::new(map))
    }
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_map(RecordObject)
    }
}

fn event<'de, D: Deserializer<'de>>(input: D) -> Result<Box<Event>, D::Error> {
    struct EventObject;

    impl<'de> Visitor<'de> for EventObject {
        type Value = Box<Event>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a named event")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            Box::<Event>::deserialize(MapAccessDeserializer::new(map))
        }
    }

    input.deserialize_map(EventObject)
}
