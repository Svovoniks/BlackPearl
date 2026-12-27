//! Match Core's Wire.Json web defaults at the plugin boundary only. Each
//! record opts in independently. Never fold dictionary keys in settings.json,
//! titles, defaults, or other values supplied by the user or the plugin.
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error, MapAccess, Visitor},
};
use serde_json::{Map, Value};
use std::{fmt, marker::PhantomData};

pub(crate) struct Object<T>(pub T);

impl<'de, T: DeserializeOwned> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);
        impl<'de, T: DeserializeOwned> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a plugin record")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = Map::new();
                while let Some((mut key, value)) = map.next_entry::<String, Value>()? {
                    key.make_ascii_lowercase();
                    // Match the last property in wire order, even with mixed casing.
                    fields.insert(key, value);
                }
                T::deserialize(Value::Object(fields))
                    .map(Object)
                    .map_err(A::Error::custom)
            }
        }
        deserializer.deserialize_map(Fields(PhantomData))
    }
}

pub(crate) fn integer<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Numeric(i32),
        Quoted(String),
    }
    match Option::<Number>::deserialize(d)? {
        None => Ok(None),
        Some(Number::Numeric(n)) => Ok(Some(n)),
        Some(Number::Quoted(s)) => s.parse().map(Some).map_err(D::Error::custom),
    }
}
