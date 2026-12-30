// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! text {
    ($name:ident, $scalar:ident($type:expr), $array:ident($items:expr)) => {
        struct $name<'q>(&'q str);

        impl sqlx::Type<sqlx::Postgres> for $name<'_> {
            fn type_info() -> sqlx::postgres::PgTypeInfo { sqlx::postgres::PgTypeInfo::$scalar($type) }
        }

        impl sqlx::postgres::PgHasArrayType for $name<'_> {
            fn array_type_info() -> sqlx::postgres::PgTypeInfo { sqlx::postgres::PgTypeInfo::$array($items) }
        }

        impl sqlx::Encode<'_, sqlx::Postgres> for $name<'_> {
            fn encode_by_ref(&self, buffer: &mut sqlx::postgres::PgArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                <&str as sqlx::Encode<'_, sqlx::Postgres>>::encode(self.0, buffer)
            }
        }
    };
}

macro_rules! enumeration {
    ($name:ident = $type:literal { $($variant:ident = $label:literal,)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant,)*
        }

        impl sqlx::Type<sqlx::Postgres> for $name {
            fn type_info() -> sqlx::postgres::PgTypeInfo { sqlx::postgres::PgTypeInfo::with_name($type) }

            fn compatible(described: &sqlx::postgres::PgTypeInfo) -> bool { matches!(described.kind(), sqlx::postgres::PgTypeKind::Enum(_)) }
        }

        impl sqlx::postgres::PgHasArrayType for $name {
            fn array_type_info() -> sqlx::postgres::PgTypeInfo { sqlx::postgres::PgTypeInfo::array_of($type) }

            fn array_compatible(described: &sqlx::postgres::PgTypeInfo) -> bool {
                matches!(described.kind(), sqlx::postgres::PgTypeKind::Array(item) if matches!(item.kind(), sqlx::postgres::PgTypeKind::Enum(_)))
            }
        }

        impl sqlx::Encode<'_, sqlx::Postgres> for $name {
            fn encode_by_ref(&self, buffer: &mut sqlx::postgres::PgArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                let label = match *self {
                    $(Self::$variant => $label,)*
                };
                <&str as sqlx::Encode<'_, sqlx::Postgres>>::encode(label, buffer)
            }
        }

        impl sqlx::Decode<'_, sqlx::Postgres> for $name {
            fn decode(value: sqlx::postgres::PgValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
                match value.as_str()? {
                    $($label => Ok(Self::$variant),)*
                    label => Err(format!("`{label}` is no {}. Run `zirbana generate` again", stringify!($name)).into()),
                }
            }
        }
    };
}

text!(Varchar, with_oid(sqlx::postgres::types::Oid(1043)), with_oid(sqlx::postgres::types::Oid(1015)));
text!(Bpchar, with_oid(sqlx::postgres::types::Oid(1042)), with_oid(sqlx::postgres::types::Oid(1014)));
text!(Name, with_oid(sqlx::postgres::types::Oid(19)), with_oid(sqlx::postgres::types::Oid(1003)));
