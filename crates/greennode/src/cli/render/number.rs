use serde::Serialize;
use serde::ser::{self, Impossible};

use super::{Error, Node, raw};

#[derive(Clone, Copy)]
pub(super) enum Token {
    Number,
    Raw(usize),
    Portal,
    PortalPayload,
}

fn invalid<T>() -> Result<T, Error> {
    Err(Error::Invalid("invalid number token".into()))
}

macro_rules! reject {
    ($name:ident, $ty:ty) => {
        fn $name(self, _: $ty) -> Result<Node, Error> {
            invalid()
        }
    };
}

pub(super) struct PortalStruct(Option<Node>);

impl ser::SerializeStruct for PortalStruct {
    type Ok = Node;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        if key != "$serde_json::private::RawValue" || self.0.is_some() {
            return invalid();
        }
        self.0 = Some(value.serialize(Token::PortalPayload)?);
        Ok(())
    }

    fn end(self) -> Result<Node, Error> {
        self.0
            .ok_or_else(|| Error::Invalid("invalid number token".into()))
    }
}

impl ser::Serializer for Token {
    type Ok = Node;
    type Error = Error;
    type SerializeSeq = Impossible<Node, Error>;
    type SerializeTuple = Impossible<Node, Error>;
    type SerializeTupleStruct = Impossible<Node, Error>;
    type SerializeTupleVariant = Impossible<Node, Error>;
    type SerializeMap = Impossible<Node, Error>;
    type SerializeStruct = PortalStruct;
    type SerializeStructVariant = Impossible<Node, Error>;

    reject!(serialize_bool, bool);
    reject!(serialize_i8, i8);
    reject!(serialize_i16, i16);
    reject!(serialize_i32, i32);
    reject!(serialize_i64, i64);
    reject!(serialize_i128, i128);
    reject!(serialize_u8, u8);
    reject!(serialize_u16, u16);
    reject!(serialize_u32, u32);
    reject!(serialize_u64, u64);
    reject!(serialize_u128, u128);
    reject!(serialize_f32, f32);
    reject!(serialize_f64, f64);
    reject!(serialize_char, char);
    reject!(serialize_bytes, &[u8]);

    fn serialize_str(self, value: &str) -> Result<Node, Error> {
        super::render_input(value.len())?;
        match self {
            Self::Number
                if value.trim() == value
                    && serde_json::from_str::<serde_json::Number>(value).is_ok() =>
            {
                Ok(Node::Number(value.into()))
            }
            Self::PortalPayload
                if matches!(value.as_bytes().first(), Some(b'-' | b'0'..=b'9'))
                    && value.trim() == value
                    && serde_json::from_str::<serde_json::Number>(value).is_ok() =>
            {
                super::render_work(value.len())?;
                Ok(Node::Number(value.into()))
            }
            Self::Raw(depth) => raw::validate(value, depth).map(Node::Raw),
            _ => invalid(),
        }
    }

    fn serialize_none(self) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_unit(self) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: &T,
    ) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Node, Error> {
        invalid()
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Error> {
        invalid()
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Error> {
        invalid()
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        invalid()
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        invalid()
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Error> {
        invalid()
    }
    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Error> {
        if matches!(self, Self::Portal) && name == "$serde_json::private::RawValue" && len == 1 {
            Ok(PortalStruct(None))
        } else {
            invalid()
        }
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        invalid()
    }
    fn collect_str<T: ?Sized + std::fmt::Display>(self, _: &T) -> Result<Node, Error> {
        invalid()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DynamicMap, project, write_json};
    use serde::ser::{Serialize, SerializeStruct, Serializer};
    use std::collections::BTreeMap;

    struct Portal<T>(T);
    impl<T: Serialize> Serialize for Portal<T> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_newtype_struct("$greennode::portal-number", &self.0)
        }
    }
    struct Callback<'a>(&'static str, &'static str, &'a str);
    impl Serialize for Callback<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut s = serializer.serialize_struct(self.0, 1)?;
            s.serialize_field(self.1, self.2)?;
            s.end()
        }
    }
    const RAW: &str = "$serde_json::private::RawValue";

    #[test]
    fn portal_marker_accepts_only_one_raw_number() {
        let value = Portal(Callback(RAW, RAW, "1E02"));
        let projected = project(&value).unwrap();
        let mut bytes = Vec::new();
        write_json(&mut bytes, &projected).unwrap();
        assert_eq!(bytes, b"1E02\n");
        for text in ["[]", "{}", "\"1\"", "true", "null", "01", "1 2", " 1", "1 "] {
            assert!(project(&Portal(Callback(RAW, RAW, text))).is_err());
        }
        assert!(project(&Portal(Callback("other", RAW, "1"))).is_err());
        assert!(project(&Portal(Callback(RAW, "other", "1"))).is_err());
        assert!(project(&Portal(Portal(Callback(RAW, RAW, "1")))).is_err());
        assert!(project(&Portal(vec![1])).is_err());
        let mut map = BTreeMap::new();
        map.insert(
            "value",
            serde_json::value::RawValue::from_string("1".into()).unwrap(),
        );
        assert!(project(&DynamicMap(&map)).is_err());
    }
}
