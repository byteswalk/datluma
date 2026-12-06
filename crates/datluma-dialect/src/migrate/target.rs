//! 只按数据库类型给出的迁移目标（迁移做深 T1 的评估报告、规范检查的国产化适配）：不连库，按类型键取方言。

use crate::{Compat, Dialect, Variant};

/// 可选的目标类型，国产库在前。
pub const TARGET_TYPES: &[&str] = &[
    "dameng",
    "kingbase_oracle",
    "kingbase_pg",
    "opengauss",
    "opengauss_a",
    "oceanbase",
    "oceanbase_oracle",
    "gbase8a",
    "mysql",
    "postgres",
    "oracle",
    "sqlserver",
];

/// 类型键对应的方言；不认识的键为 None。
pub fn target_dialect(key: &str) -> Option<Dialect> {
    Some(match key {
        "dameng" => Dialect::new(Variant::Dameng),
        "kingbase_oracle" => Dialect::new(Variant::Kingbase).with_compat(Compat::Oracle),
        "kingbase_pg" => Dialect::new(Variant::Kingbase),
        "opengauss" => Dialect::new(Variant::OpenGauss),
        "opengauss_a" => Dialect::new(Variant::OpenGauss).with_compat(Compat::Oracle),
        "oceanbase" => Dialect::new(Variant::OceanBase),
        "oceanbase_oracle" => Dialect::new(Variant::OceanBaseOracle),
        "gbase8a" => Dialect::new(Variant::Gbase8a),
        "mysql" => Dialect::new(Variant::MySql),
        "postgres" => Dialect::new(Variant::Postgres),
        "oracle" => Dialect::new(Variant::Oracle),
        "sqlserver" => Dialect::new(Variant::SqlServer),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_type_has_a_dialect() {
        for k in TARGET_TYPES {
            assert!(target_dialect(k).is_some(), "{k}");
        }
        assert!(target_dialect("kingbase_oracle").unwrap().oracle_mode());
        assert!(target_dialect("nope").is_none());
    }
}
