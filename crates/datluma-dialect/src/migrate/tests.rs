use std::collections::BTreeMap;

use datluma_core::schema::{
    CheckConstraint, Column, ForeignKey, Index, IndexColumn, PrimaryKey, Sequence, Table, UniqueConstraint,
};
use datluma_core::{ColumnType, Lang, LogicalType};

use super::*;
use crate::Variant;

fn col(name: &str, native: &str) -> Column {
    Column {
        name: name.into(),
        ordinal: 0,
        data_type: ColumnType { native: native.into(), logical: LogicalType::Other },
        nullable: true,
        default: None,
        comment: None,
        auto_increment: false,
        generated: None,
    }
}

fn idx(name: &str, cols: &[&str]) -> Index {
    Index {
        name: name.into(),
        columns: cols.iter().map(|c| IndexColumn { name: c.to_string(), descending: false }).collect(),
        unique: false,
        method: None,
    }
}

/// PG 中的源结构：serial 主键、各种默认值、数组列、检查约束、表达式索引、外键（一个引用范围外的表）、生成列、序列。
fn pg_source() -> (Vec<Table>, Vec<Sequence>) {
    let mut id = col("id", "bigint");
    id.nullable = false;
    id.auto_increment = true;
    id.default = Some("nextval('customers_id_seq'::regclass)".into());
    let mut name = col("name", "character varying(50)");
    name.nullable = false;
    name.default = Some("'n/a'::character varying".into());
    name.comment = Some("Customer name".into());
    let mut active = col("active", "boolean");
    active.default = Some("true".into());
    let mut created = col("created", "timestamp(6) without time zone");
    created.default = Some("now()".into());
    let mut balance = col("balance", "numeric(12,2)");
    balance.default = Some("0".into());
    let customers = Table {
        name: "customers".into(),
        comment: Some("Customers".into()),
        columns: vec![
            id,
            name,
            col("email", "character varying(100)"),
            active,
            created,
            balance,
            col("tags", "text[]"),
            col("note", "text"),
        ],
        primary_key: Some(PrimaryKey { name: Some("customers_pkey".into()), columns: vec!["id".into()] }),
        uniques: vec![UniqueConstraint {
            name: Some("customers_email_key".into()),
            columns: vec!["email".into()],
        }],
        checks: vec![CheckConstraint {
            name: Some("ck_balance".into()),
            expression: "(balance >= (0)::numeric)".into(),
        }],
        indexes: vec![
            idx("ix_customers_name", &["name"]),
            Index { method: Some("gin".into()), ..idx("ix_customers_note", &["note"]) },
            idx("ix_customers_lower", &["lower((email)::text)"]),
        ],
        ..Default::default()
    };
    let mut oid = col("id", "integer");
    oid.nullable = false;
    oid.default = Some("nextval('order_seq'::regclass)".into());
    let mut status = col("status", "character varying(10)");
    status.default = Some("'new'::character varying".into());
    let mut placed = col("placed", "date");
    placed.default = Some("CURRENT_DATE".into());
    let mut code = col("code", "uuid");
    code.default = Some("gen_random_uuid()".into());
    let mut double = col("double_amount", "numeric(12,2)");
    double.generated = Some("(amount * (2)::numeric)".into());
    let orders = Table {
        name: "orders".into(),
        columns: vec![
            oid,
            col("customer_id", "bigint"),
            col("product_id", "integer"),
            col("amount", "numeric(10,2)"),
            double,
            status,
            placed,
            code,
            col("pos", "point"),
        ],
        primary_key: Some(PrimaryKey { name: Some("orders_pkey".into()), columns: vec!["id".into()] }),
        foreign_keys: vec![
            ForeignKey {
                name: Some("fk_orders_customer".into()),
                columns: vec!["customer_id".into()],
                ref_schema: None,
                ref_table: "customers".into(),
                ref_columns: vec!["id".into()],
                on_delete: Some("CASCADE".into()),
                on_update: Some("CASCADE".into()),
            },
            ForeignKey {
                name: Some("fk_orders_product".into()),
                columns: vec!["product_id".into()],
                ref_schema: None,
                ref_table: "products".into(),
                ref_columns: vec!["id".into()],
                on_delete: None,
                on_update: None,
            },
        ],
        checks: vec![CheckConstraint {
            name: Some("ck_status".into()),
            expression: "((status)::text = ANY ((ARRAY['new'::character varying, 'paid'::character varying])::text[]))"
                .into(),
        }],
        ..Default::default()
    };
    let seq = |name: &str, max: &str, cache| Sequence {
        name: name.into(),
        start: Some("1".into()),
        increment: Some("1".into()),
        min_value: Some("1".into()),
        max_value: Some(max.into()),
        cycle: false,
        cache: Some(cache),
    };
    (
        vec![customers, orders],
        vec![seq("customers_id_seq", "9223372036854775807", 1), seq("order_seq", "9223372036854775807", 20)],
    )
}

fn input<'a>(
    src: Variant,
    tgt: Variant,
    tables: &'a [Table],
    sequences: &'a [Sequence],
) -> MigrationInput<'a> {
    MigrationInput {
        source: Dialect::new(src),
        target: Dialect::new(tgt),
        tables,
        sequences,
        target_tables: &[],
        target_sequences: &[],
    }
}

fn render(draft: &MigrationDraft, tgt: Variant) -> String {
    let mut out = String::new();
    for n in &draft.notes {
        out += &format!(
            "{:?} {}{}{}: {}\n",
            n.level,
            n.object,
            n.column.as_ref().map(|c| format!(".{c}")).unwrap_or_default(),
            n.item.as_ref().map(|c| format!(" [{c}]")).unwrap_or_default(),
            n.message.render(Lang::En)
        );
    }
    let script = migration_script(&Dialect::new(tgt), "app", draft, &BTreeMap::new(), &[]).unwrap();
    out + "\n" + &script_text(tgt.family(), &script)
}

/// 不认识的类型都确认按文本迁移。
fn accept_unknown(settings: &mut MigrationSettings) {
    for (t, c) in [("customers", "tags"), ("orders", "pos")] {
        settings
            .tables
            .entry(t.into())
            .or_default()
            .columns
            .insert(c.into(), ColumnOverride { accept: true, ..Default::default() });
    }
}

#[test]
fn pg_to_each_family() {
    let (tables, sequences) = pg_source();
    let mut settings = MigrationSettings::default();
    accept_unknown(&mut settings);
    for (tgt, name) in [
        (Variant::MySql, "pg_to_mysql"),
        (Variant::Oracle, "pg_to_oracle"),
        (Variant::Dameng, "pg_to_dameng"),
        (Variant::OpenGauss, "pg_to_opengauss"),
        (Variant::SqlServer, "pg_to_sqlserver"),
        (Variant::Db2, "pg_to_db2"),
        (Variant::H2, "pg_to_h2"),
    ] {
        let draft = migrate(&input(Variant::Postgres, tgt, &tables, &sequences), &settings);
        assert!(!draft.blocked(), "{name}");
        insta::assert_snapshot!(name, render(&draft, tgt));
    }
}

#[test]
fn unknown_types_block_until_accepted() {
    let (tables, sequences) = pg_source();
    let draft = migrate(
        &input(Variant::Postgres, Variant::MySql, &tables, &sequences),
        &MigrationSettings::default(),
    );
    let blocked: Vec<_> = draft
        .notes
        .iter()
        .filter(|n| n.level == NoteLevel::Unsupported)
        .map(|n| format!("{}.{}", n.object, n.column.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(blocked, ["customers.tags", "orders.pos"]);
    assert!(draft.blocked());
}

/// Oracle 源：DATE、NUMBER、CLOB、标识列、序列默认值、系统序列。
#[test]
fn oracle_to_pg_and_mysql() {
    let mut id = col("ID", "NUMBER(10)");
    id.nullable = false;
    id.auto_increment = true;
    let mut created = col("CREATED", "DATE");
    created.default = Some("SYSDATE".into());
    let mut no = col("NO", "NUMBER(19)");
    no.default = Some("\"APP\".\"DOC_SEQ\".\"NEXTVAL\"".into());
    let mut flag = col("FLAG", "NUMBER(1)");
    flag.default = Some("0".into());
    let docs = Table {
        name: "DOCS".into(),
        columns: vec![
            id,
            no,
            col("TITLE", "VARCHAR2(200 CHAR)"),
            col("BODY", "CLOB"),
            created,
            flag,
            col("PRICE", "NUMBER"),
        ],
        primary_key: Some(PrimaryKey { name: Some("PK_DOCS".into()), columns: vec!["ID".into()] }),
        indexes: vec![idx("IX_DOCS_BODY", &["BODY"]), idx("IX_DOCS_TITLE", &["TITLE"])],
        checks: vec![CheckConstraint {
            name: Some("CK_FLAG".into()),
            expression: "\"FLAG\" IN (0,1)".into(),
        }],
        ..Default::default()
    };
    let seqs = vec![
        Sequence {
            name: "DOC_SEQ".into(),
            start: Some("100".into()),
            increment: Some("1".into()),
            min_value: Some("1".into()),
            max_value: Some("9999999999999999999999999999".into()),
            cycle: false,
            cache: Some(20),
        },
        Sequence {
            name: "ISEQ$$_12345".into(),
            start: Some("1".into()),
            increment: Some("1".into()),
            min_value: None,
            max_value: None,
            cycle: false,
            cache: None,
        },
    ];
    let tables = [docs];
    let mut settings = MigrationSettings::default();
    settings.type_rules.push(TypeRule { source: "NUMBER(1)".into(), target: "BOOLEAN".into() });
    let draft = migrate(&input(Variant::Oracle, Variant::Postgres, &tables, &seqs), &settings);
    insta::assert_snapshot!("oracle_to_pg", render(&draft, Variant::Postgres));
    let draft =
        migrate(&input(Variant::Oracle, Variant::MySql, &tables, &seqs), &MigrationSettings::default());
    insta::assert_snapshot!("oracle_to_mysql", render(&draft, Variant::MySql));
}

/// H2 源：元数据里的标准类型名、标识列、序列默认值（NEXT VALUE FOR）、RANDOM_UUID()、带时区的时间戳。
#[test]
fn h2_to_mysql_oracle_pg() {
    let mut id = col("ID", "BIGINT");
    id.nullable = false;
    id.auto_increment = true;
    let mut no = col("NO", "BIGINT");
    no.default = Some("NEXT VALUE FOR \"PUBLIC\".\"DOC_SEQ\"".into());
    let mut key = col("KEY", "UUID");
    key.default = Some("RANDOM_UUID()".into());
    let mut created = col("CREATED", "TIMESTAMP WITH TIME ZONE");
    created.default = Some("CURRENT_TIMESTAMP".into());
    let mut day = col("DAY", "DATE");
    day.default = Some("CURRENT_DATE".into());
    let docs = Table {
        name: "DOCS".into(),
        columns: vec![
            id,
            no,
            key,
            col("TITLE", "VARCHAR_IGNORECASE(200)"),
            col("BODY", "CLOB"),
            created,
            day,
            col("PRICE", "DECFLOAT"),
            col("AMOUNT", "NUMERIC(12,2)"),
            col("FLAG", "BOOLEAN"),
            col("TINY", "TINYINT"),
            col("BIN", "VARBINARY(16)"),
            col("TS9", "TIMESTAMP(9)"),
        ],
        primary_key: Some(PrimaryKey { name: Some("CONSTRAINT_2".into()), columns: vec!["ID".into()] }),
        indexes: vec![idx("IX_DOCS_TITLE", &["TITLE"])],
        ..Default::default()
    };
    let seqs = vec![Sequence {
        name: "DOC_SEQ".into(),
        start: Some("100".into()),
        increment: Some("1".into()),
        min_value: Some("1".into()),
        max_value: Some("9223372036854775807".into()),
        cycle: false,
        cache: Some(32),
    }];
    let tables = [docs];
    for (tgt, name) in
        [(Variant::MySql, "h2_to_mysql"), (Variant::Oracle, "h2_to_oracle"), (Variant::Postgres, "h2_to_pg")]
    {
        let draft = migrate(&input(Variant::H2, tgt, &tables, &seqs), &MigrationSettings::default());
        assert!(!draft.blocked(), "{name}");
        insta::assert_snapshot!(name, render(&draft, tgt));
    }
}

#[test]
fn overrides_names_and_skips() {
    let (tables, sequences) = pg_source();
    let mut settings = MigrationSettings::default();
    settings.options.name_case = Some(NameCase::Keep);
    settings.options.checks = false;
    settings.options.comments = false;
    settings.sequences.insert("order_seq".into(), SequenceOverride { skip: true, ..Default::default() });
    let ov = settings.tables.entry("customers".into()).or_default();
    ov.name = Some("Client".into());
    ov.columns.insert("tags".into(), ColumnOverride { skip: true, ..Default::default() });
    ov.columns.insert(
        "note".into(),
        ColumnOverride { data_type: Some("VARCHAR2(4000)".into()), ..Default::default() },
    );
    ov.columns
        .insert("created".into(), ColumnOverride { default: Some(String::new()), ..Default::default() });
    settings.tables.insert("orders".into(), TableOverride { skip: true, ..Default::default() });
    let draft = migrate(&input(Variant::Postgres, Variant::Oracle, &tables, &sequences), &settings);
    assert!(!draft.blocked());
    assert_eq!(draft.tables.len(), 1);
    assert!(draft.sequences.is_empty());
    let t = &draft.tables[0].target;
    assert_eq!(t.name, "Client");
    assert!(t.comment.is_none() && t.checks.is_empty());
    assert_eq!(
        t.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["id", "name", "email", "active", "created", "balance", "note"]
    );
    assert_eq!(t.columns[6].data_type.native, "VARCHAR2(4000)");
    assert_eq!(t.columns[4].default, None);
    assert_eq!(draft.tables[0].columns[6], ColumnMapping { source: "tags".into(), target: None });
}

#[test]
fn name_conflicts_and_length() {
    let t = |name: &str| Table {
        name: name.into(),
        columns: vec![col("a", "int"), col("A", "int")],
        ..Default::default()
    };
    let tables = [t("Item"), t("ITEM"), t(&"x".repeat(70))];
    let draft =
        migrate(&input(Variant::MySql, Variant::Postgres, &tables, &[]), &MigrationSettings::default());
    let msgs: Vec<String> = draft
        .notes
        .iter()
        .filter(|n| n.level == NoteLevel::Unsupported)
        .map(|n| {
            format!(
                "{}{} {}",
                n.object,
                n.column.as_ref().map(|c| format!(".{c}")).unwrap_or_default(),
                n.message.render(Lang::En)
            )
        })
        .collect();
    assert_eq!(msgs.len(), 5, "{msgs:#?}");
    assert!(msgs[0].starts_with("Item.A Name a conflicts with a"), "{msgs:#?}");
    assert!(msgs.iter().any(|m| m.starts_with("ITEM Name item conflicts with Item")), "{msgs:#?}");
    assert!(msgs.iter().any(|m| m.contains("exceeds")), "{msgs:#?}");
}

#[test]
fn existing_tables_follow_the_chosen_action() {
    let (tables, sequences) = pg_source();
    let mut settings = MigrationSettings::default();
    accept_unknown(&mut settings);
    let existing = Table {
        name: "CUSTOMERS".into(),
        columns: vec![col("ID", "NUMBER(19)")],
        indexes: vec![idx("IX_OLD_NAME", &["NAME"])],
        uniques: vec![UniqueConstraint { name: Some("UK_OLD".into()), columns: vec!["EMAIL".into()] }],
        ..Default::default()
    };
    let target_tables = [existing];
    let inp = MigrationInput {
        target_tables: &target_tables,
        target_sequences: &["ORDER_SEQ".to_string()],
        ..input(Variant::Postgres, Variant::Oracle, &tables, &sequences)
    };
    let draft = migrate(&inp, &settings);
    assert!(draft.tables[0].exists && !draft.tables[1].exists);
    assert!(draft.sequences[0].exists);
    let d = Dialect::new(Variant::Oracle);
    let kinds = |action: Option<ExistingAction>| {
        let existing: BTreeMap<_, _> = action.into_iter().map(|a| ("customers".to_string(), a)).collect();
        migration_script(&d, "APP", &draft, &existing, &target_tables)
            .unwrap()
            .iter()
            .filter(|s| s.object == "customers")
            .map(|s| format!("{:?}", s.kind))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(kinds(None), "");
    assert_eq!(kinds(Some(ExistingAction::Skip)), "");
    assert_eq!(
        kinds(Some(ExistingAction::Recreate)),
        "DropTable CreateTable Comment Comment Index Unique Check"
    );
    assert_eq!(kinds(Some(ExistingAction::MissingOnly)), "Check");
    // 追加数据、清空后导入不动结构
    assert_eq!(kinds(Some(ExistingAction::Append)), "");
    assert_eq!(kinds(Some(ExistingAction::Replace)), "");
    assert!(ExistingAction::Replace.copies_data() && !ExistingAction::MissingOnly.copies_data());
    // 外键要求两张表都建好
    let script = migration_script(&d, "APP", &draft, &BTreeMap::new(), &target_tables).unwrap();
    let fk = script.iter().find(|s| s.kind == StatementKind::ForeignKey).unwrap();
    assert_eq!(fk.requires, ["orders", "customers"]);
}

#[test]
fn mysql57_target_drops_checks_and_descending() {
    let (mut tables, sequences) = pg_source();
    tables[0].indexes[0].columns[0].descending = true;
    let mut i = input(Variant::Postgres, Variant::MySql, &tables, &sequences);
    i.target = Dialect::new(Variant::MySql).with_version(Some(50744));
    let draft = migrate(&i, &MigrationSettings::default());
    let t = &draft.tables[0].target;
    assert!(t.checks.is_empty());
    assert!(t.indexes.iter().all(|x| x.columns.iter().all(|c| !c.descending)));
    let lossy: Vec<_> = draft
        .notes
        .iter()
        .filter(|n| n.level == NoteLevel::Lossy && n.object == "customers")
        .map(|n| n.message.render(Lang::En))
        .collect();
    assert!(lossy.iter().any(|m| m.contains("check constraints are not migrated")), "{lossy:?}");
    assert!(lossy.iter().any(|m| m.contains("descending indexes")), "{lossy:?}");

    // 8.0.16 起照常迁移
    i.target = Dialect::new(Variant::MySql).with_version(Some(80044));
    let draft = migrate(&i, &MigrationSettings::default());
    let t = &draft.tables[0].target;
    assert_eq!(t.checks.len(), 1);
    assert!(t.indexes[0].columns[0].descending);
}

/// GBase 8a 的分布方式：迁到 8a 原样带上，迁到别处给有损提示。
#[test]
fn gbase8a_distribution_kept_only_on_gbase8a() {
    let t = Table {
        name: "d".into(),
        columns: vec![col("id", "int"), col("k", "int")],
        distribution: Some("DISTRIBUTED BY('k')".into()),
        ..Default::default()
    };
    let tables = vec![t];
    let lossy = |draft: &MigrationDraft| {
        draft
            .notes
            .iter()
            .any(|n| n.level == NoteLevel::Lossy && n.message.render(Lang::En).contains("distribution"))
    };
    let draft =
        migrate(&input(Variant::Gbase8a, Variant::Gbase8a, &tables, &[]), &MigrationSettings::default());
    assert_eq!(draft.tables[0].target.distribution.as_deref(), Some("DISTRIBUTED BY('k')"));
    assert!(!lossy(&draft));
    let draft =
        migrate(&input(Variant::Gbase8a, Variant::MySql, &tables, &[]), &MigrationSettings::default());
    assert_eq!(draft.tables[0].target.distribution, None);
    assert!(lossy(&draft));
}

#[test]
fn kingbase_number_cast_becomes_numeric() {
    assert_eq!(kingbase_number_casts("(amount >= (0)::number)"), "(amount >= (0)::numeric)");
    assert_eq!(kingbase_number_casts("x::number_t > (1)::number"), "x::number_t > (1)::numeric");
    assert_eq!(kingbase_number_casts("a > 0"), "a > 0");
}

/// GaussDB 的 A 模式把 BIGINT 标识列存成不限精度的 NUMERIC：迁到 MySQL 是 BIGINT 自增，不报定点数的有损提示。
#[test]
fn unbounded_numeric_identity_becomes_bigint() {
    let (mut tables, sequences) = pg_source();
    tables[0].columns[0].data_type = ColumnType {
        native: "numeric".into(),
        logical: LogicalType::Decimal { precision: None, scale: None },
    };
    let i = input(Variant::GaussDb, Variant::MySql, &tables, &sequences);
    let draft = migrate(&i, &MigrationSettings::default());
    let id = &draft.tables[0].target.columns[0];
    assert!(id.auto_increment);
    assert_eq!(id.data_type.logical, LogicalType::Int { bits: 64 });
    assert_eq!(id.data_type.native, "BIGINT");
    let notes: Vec<_> = draft
        .notes
        .iter()
        .filter(|n| n.object == "customers" && n.column.as_deref() == Some("id"))
        .map(|n| n.message.render(Lang::En))
        .collect();
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn renamed_table_renames_its_constraints() {
    let (tables, sequences) = pg_source();
    let mut settings = MigrationSettings::default();
    accept_unknown(&mut settings);
    settings.tables.insert(
        "customers".into(),
        TableOverride { name: Some("customers_arch".into()), ..Default::default() },
    );
    let draft = migrate(&input(Variant::Postgres, Variant::Postgres, &tables, &sequences), &settings);
    let t = &draft.tables[0].target;
    assert_eq!(t.name, "customers_arch");
    assert_eq!(t.primary_key.as_ref().unwrap().name.as_deref(), Some("customers_arch_pkey"));
    assert_eq!(t.uniques[0].name.as_deref(), Some("customers_arch_email_key"));
    assert_eq!(t.checks[0].name.as_deref(), Some("ck_balance"), "不含表名的不动");
    assert_eq!(
        draft.tables[1].target.primary_key.as_ref().unwrap().name.as_deref(),
        Some("orders_pkey"),
        "没改名的表不动"
    );
    assert_eq!(renamed("PK_Customers_ID", "customers", "C2"), "PK_C2_ID");
}
