/// UUIDv7 newtype stored and serialized as the hyphenated string.
#[macro_export]
macro_rules! id_type {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub $crate::uuid::Uuid);

        impl $name {
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self($crate::uuid::Uuid::now_v7())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(&self.0, f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = $crate::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                $crate::uuid::Uuid::parse_str(s).map(Self).map_err(|e| {
                    $crate::Error::Invalid(format!("{}: invalid id {s:?}: {e}", stringify!($name)))
                })
            }
        }

        impl $crate::schemars::JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }
            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($name).into()
            }
            fn json_schema(_: &mut $crate::schemars::SchemaGenerator) -> $crate::schemars::Schema {
                $crate::schemars::json_schema!({ "type": "string", "format": "uuid" })
            }
        }

        $crate::sqlite_text!($name);
    };
}

/// Fieldless enum stored as a string; must match the CHECK constraints in the migrations.
#[macro_export]
macro_rules! string_enum {
    ($(#[$m:meta])* pub enum $name:ident { $($(#[$vm:meta])* $variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $($(#[$vm])* #[serde(rename = $s)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $s),+
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = $crate::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($s => Ok($name::$variant),)+
                    other => Err($crate::Error::Invalid(format!(
                        "{}: unknown value {other:?}", stringify!($name)
                    ))),
                }
            }
        }

        impl $crate::schemars::JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }
            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($name).into()
            }
            fn json_schema(_: &mut $crate::schemars::SchemaGenerator) -> $crate::schemars::Schema {
                $crate::schemars::json_schema!({ "type": "string", "enum": [$($s),+] })
            }
        }

        $crate::sqlite_text!($name);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! sqlite_text {
    ($name:ident) => {
        impl $crate::sqlx::Type<$crate::sqlx::Sqlite> for $name {
            fn type_info() -> $crate::sqlx::sqlite::SqliteTypeInfo {
                <str as $crate::sqlx::Type<$crate::sqlx::Sqlite>>::type_info()
            }
            fn compatible(ty: &$crate::sqlx::sqlite::SqliteTypeInfo) -> bool {
                <str as $crate::sqlx::Type<$crate::sqlx::Sqlite>>::compatible(ty)
            }
        }

        impl $crate::sqlx::Encode<'_, $crate::sqlx::Sqlite> for $name {
            fn encode_by_ref(
                &self,
                buf: &mut $crate::sqlx::sqlite::SqliteArgumentsBuffer,
            ) -> Result<$crate::sqlx::encode::IsNull, $crate::sqlx::error::BoxDynError> {
                $crate::sqlx::Encode::<$crate::sqlx::Sqlite>::encode(self.to_string(), buf)
            }
        }

        impl<'r> $crate::sqlx::Decode<'r, $crate::sqlx::Sqlite> for $name {
            fn decode(
                v: $crate::sqlx::sqlite::SqliteValueRef<'r>,
            ) -> Result<Self, $crate::sqlx::error::BoxDynError> {
                Ok(<&str as $crate::sqlx::Decode<$crate::sqlx::Sqlite>>::decode(v)?.parse()?)
            }
        }
    };
}
