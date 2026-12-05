package datluma.bridge;

import java.io.*;
import java.sql.*;
import java.util.*;

/**
 * 通用 JDBC 连接的元数据：方言模板（crates/datluma-dialect/sql/jdbc.sql）里每段是一条 `--jdbc:名字 键=? …` 指令，
 * 参数按 `?` 的顺序绑定。这里用 DatabaseMetaData 回答，结果列名与其他方言的模板相同，交给同一套元数据解析。
 * 结果一次读进内存：元数据只是名字和定义，量不大。
 */
final class Meta {
    static final String PREFIX = "--jdbc:";

    /** 一个内存里的结果：列名、类型名（只用于显示）和各行的值（String、Long、Boolean 或 null）。 */
    static final class Table {
        final String[] columns;
        final String[] types;
        final List<Object[]> rows = new ArrayList<>();

        Table(String... spec) {
            columns = new String[spec.length];
            types = new String[spec.length];
            for (int i = 0; i < spec.length; i++) {
                String[] p = spec[i].split(":");
                columns[i] = p[0];
                types[i] = p.length > 1 ? p[1] : "VARCHAR";
            }
        }

        void add(Object... row) { rows.add(row); }
    }

    private final Connection conn;
    private final DatabaseMetaData md;
    private final Map<String, String> args;

    private Meta(Connection conn, Map<String, String> args) throws SQLException {
        this.conn = conn;
        this.md = conn.getMetaData();
        this.args = args;
    }

    /** 解析指令：`--jdbc:名字 a=? b=?`，参数按顺序取；`set_schema` 的参数直接写在后面。 */
    static Table run(Connection conn, String sql, List<String> params) throws Exception {
        String body = sql.substring(PREFIX.length()).trim();
        int sp = body.indexOf(' ');
        String name = sp < 0 ? body : body.substring(0, sp);
        String rest = sp < 0 ? "" : body.substring(sp + 1).trim();
        if (name.equals("set_schema")) {
            if (schemaless(conn.getMetaData())) conn.setCatalog(rest); else conn.setSchema(rest);
            return null;
        }
        Map<String, String> args = new HashMap<>();
        int next = 0;
        for (String tok : rest.isEmpty() ? new String[0] : rest.split("\\s+")) {
            int eq = tok.indexOf('=');
            if (eq < 0) throw new SQLException("bad jdbc meta argument " + tok);
            args.put(tok.substring(0, eq), tok.substring(eq + 1).equals("?") ? params.get(next++) : tok.substring(eq + 1));
        }
        Meta m = new Meta(conn, args);
        switch (name) {
            case "current_schema": return m.currentSchema();
            case "quote": return m.quote();
            case "schemas": return m.schemas();
            case "tables": return m.objects(false);
            case "views": return m.objects(true);
            case "columns": return m.columns();
            case "keys": return m.keys();
            case "indexes": return m.indexes();
            default: throw new SQLException("unknown jdbc meta call " + name);
        }
    }

    /** 没有 schema 只有库（catalog）的数据库：库当作 schema 显示和使用。 */
    static boolean schemaless(DatabaseMetaData md) throws SQLException {
        try (ResultSet rs = md.getSchemas()) {
            if (rs.next()) return false;
        }
        try (ResultSet rs = md.getCatalogs()) {
            return rs.next();
        }
    }

    private String catalog() throws SQLException { return schemaless(md) ? args.get("schema") : null; }

    private String schema() throws SQLException { return schemaless(md) ? null : args.get("schema"); }

    /** 模板里的过滤词是 LIKE 模式（`%词%`，`!` 转义）：还原成词，不分大小写地包含匹配。 */
    private boolean matches(String name) {
        String f = args.get("filter");
        if (f == null) return true;
        StringBuilder w = new StringBuilder();
        String inner = f.length() >= 2 ? f.substring(1, f.length() - 1) : f;
        for (int i = 0; i < inner.length(); i++) {
            char c = inner.charAt(i);
            if (c == '!' && i + 1 < inner.length()) c = inner.charAt(++i);
            w.append(c);
        }
        return name != null && name.toLowerCase(Locale.ROOT).contains(w.toString().toLowerCase(Locale.ROOT));
    }

    /** 驱动括名字用的引号（`getIdentifierQuoteString`）：MySQL、Hive、Spark 等是反引号。 */
    private Table quote() throws SQLException {
        Table t = new Table("quote");
        String q = md.getIdentifierQuoteString();
        t.add(q == null ? "" : q.trim());
        return t;
    }

    private Table currentSchema() throws SQLException {
        Table t = new Table("schema");
        // Db2 的 CURRENT SCHEMA 是定长 CHAR，带尾随空格。
        String s = schemaless(md) ? conn.getCatalog() : conn.getSchema();
        t.add(s == null ? null : s.trim());
        return t;
    }

    private static final Set<String> SYSTEM = new HashSet<>(Arrays.asList(
        "INFORMATION_SCHEMA", "PG_CATALOG", "SYS", "SYSTEM", "SYSIBM", "SYSCAT", "SYSFUN", "SYSPROC", "SYSSTAT",
        "SYSTOOLS", "SYSCS_UTIL", "SYSCS_DIAG", "MYSQL", "PERFORMANCE_SCHEMA",
        "NULLID", "SQLJ", "SYSIBMADM", "SYSIBMINTERNAL", "SYSIBMTS", "SYSPUBLIC"));

    private Table schemas() throws SQLException {
        Table t = new Table("name", "is_system:BOOLEAN");
        boolean byCatalog = schemaless(md);
        try (ResultSet rs = byCatalog ? md.getCatalogs() : md.getSchemas()) {
            while (rs.next()) {
                String n = rs.getString(byCatalog ? "TABLE_CAT" : "TABLE_SCHEM");
                if (matches(n)) t.add(n, SYSTEM.contains(n.toUpperCase(Locale.ROOT)));
            }
        }
        return t;
    }

    private static boolean isView(String type) { return type != null && type.toUpperCase(Locale.ROOT).contains("VIEW"); }

    /** 表或视图。系统表、临时表、同义词等其他种类不列出。 */
    private Table objects(boolean views) throws SQLException {
        Table t = views ? new Table("name", "comment") : new Table("name", "comment", "partition");
        String table = args.get("table");
        try (ResultSet rs = md.getTables(catalog(), schema(), table == null ? "%" : escape(table), null)) {
            while (rs.next()) {
                String type = rs.getString("TABLE_TYPE");
                String up = type == null ? "" : type.toUpperCase(Locale.ROOT);
                boolean isTable = up.equals("TABLE") || up.equals("BASE TABLE");
                if (views ? !isView(type) || up.contains("MATERIALIZED") : !isTable) continue;
                String n = rs.getString("TABLE_NAME");
                if (table != null && !table.equals(n)) continue;
                if (!matches(n)) continue;
                if (views) t.add(n, rs.getString("REMARKS")); else t.add(n, rs.getString("REMARKS"), null);
            }
        }
        return t;
    }

    /** 名字作为元数据查询的模式时，`_` 和 `%` 要转义。 */
    private String escape(String name) throws SQLException {
        String e = md.getSearchStringEscape();
        if (e == null || e.isEmpty()) return name;
        return name.replace(e, e + e).replace("_", e + "_").replace("%", e + "%");
    }

    /** 不给表名时取整个 schema 的表（主键、外键、索引的元数据只能按表查）。 */
    private List<String> tables() throws SQLException {
        String table = args.get("table");
        if (table != null) return Collections.singletonList(table);
        List<String> out = new ArrayList<>();
        try (ResultSet rs = md.getTables(catalog(), schema(), "%", null)) {
            while (rs.next()) {
                String up = String.valueOf(rs.getString("TABLE_TYPE")).toUpperCase(Locale.ROOT);
                if (up.equals("TABLE") || up.equals("BASE TABLE")) out.add(rs.getString("TABLE_NAME"));
            }
        }
        return out;
    }

    private static final Set<Integer> SIZED = new HashSet<>(Arrays.asList(
        Types.CHAR, Types.VARCHAR, Types.NCHAR, Types.NVARCHAR, Types.BINARY, Types.VARBINARY));

    private Table columns() throws SQLException {
        Table t = new Table("table_name", "name", "ordinal:INTEGER", "type_text", "nullable:BOOLEAN", "default_value",
            "comment", "auto_increment:BOOLEAN", "generated");
        String table = args.get("table");
        try (ResultSet rs = md.getColumns(catalog(), schema(), table == null ? "%" : escape(table), "%")) {
            while (rs.next()) {
                String tn = rs.getString("TABLE_NAME");
                if (table != null && !table.equals(tn)) continue;
                int type = rs.getInt("DATA_TYPE");
                String typeName = rs.getString("TYPE_NAME");
                int size = rs.getInt("COLUMN_SIZE");
                boolean hasSize = !rs.wasNull() && size > 0;
                int digits = rs.getInt("DECIMAL_DIGITS");
                boolean hasDigits = !rs.wasNull();
                String text = typeName;
                if (typeName != null && !typeName.contains("(")) {
                    if (SIZED.contains(type) && hasSize) text = typeName + "(" + size + ")";
                    else if ((type == Types.DECIMAL || type == Types.NUMERIC) && hasSize) {
                        text = typeName + "(" + size + (hasDigits ? "," + digits : "") + ")";
                    }
                }
                t.add(tn, rs.getString("COLUMN_NAME"), (long) rs.getInt("ORDINAL_POSITION"), text,
                    rs.getInt("NULLABLE") != DatabaseMetaData.columnNoNulls, rs.getString("COLUMN_DEF"),
                    rs.getString("REMARKS"), yes(rs, "IS_AUTOINCREMENT"), yes(rs, "IS_GENERATEDCOLUMN") ? "STORED" : null);
            }
        }
        return t;
    }

    /** JDBC 4.1 起才有的列：老驱动没有时当作否。 */
    private static boolean yes(ResultSet rs, String column) {
        try {
            return "YES".equalsIgnoreCase(rs.getString(column));
        } catch (SQLException e) {
            return false;
        }
    }

    private static String rule(int r) {
        switch (r) {
            case DatabaseMetaData.importedKeyCascade: return "CASCADE";
            case DatabaseMetaData.importedKeySetNull: return "SET NULL";
            case DatabaseMetaData.importedKeySetDefault: return "SET DEFAULT";
            case DatabaseMetaData.importedKeyRestrict: return "RESTRICT";
            default: return "NO ACTION";
        }
    }

    private Table keys() throws SQLException {
        Table t = new Table("table_name", "constraint_name", "constraint_type", "column_name", "position:INTEGER",
            "ref_schema", "ref_table", "ref_column", "on_delete", "on_update");
        for (String table : tables()) {
            try (ResultSet rs = md.getPrimaryKeys(catalog(), schema(), table)) {
                while (rs.next()) {
                    String n = rs.getString("PK_NAME");
                    t.add(table, n == null ? "PRIMARY" : n, "P", rs.getString("COLUMN_NAME"), (long) rs.getInt("KEY_SEQ"),
                        null, null, null, null, null);
                }
            }
            try (ResultSet rs = md.getImportedKeys(catalog(), schema(), table)) {
                while (rs.next()) {
                    String n = rs.getString("FK_NAME");
                    String refSchema = rs.getString(schemaless(md) ? "PKTABLE_CAT" : "PKTABLE_SCHEM");
                    t.add(table, n == null ? "FK_" + rs.getString("PKTABLE_NAME") : n, "F", rs.getString("FKCOLUMN_NAME"),
                        (long) rs.getInt("KEY_SEQ"), refSchema, rs.getString("PKTABLE_NAME"), rs.getString("PKCOLUMN_NAME"),
                        rule(rs.getInt("DELETE_RULE")), rule(rs.getInt("UPDATE_RULE")));
                }
            }
        }
        return t;
    }

    /** 索引（不含主键背后的索引）。只按表查，不估算统计信息。 */
    private Table indexes() throws SQLException {
        Table t = new Table("table_name", "index_name", "is_unique:BOOLEAN", "method", "column_expr", "position:INTEGER",
            "descending:BOOLEAN");
        for (String table : tables()) {
            Set<String> pk = new HashSet<>();
            try (ResultSet rs = md.getPrimaryKeys(catalog(), schema(), table)) {
                while (rs.next()) if (rs.getString("PK_NAME") != null) pk.add(rs.getString("PK_NAME"));
            }
            try (ResultSet rs = md.getIndexInfo(catalog(), schema(), table, false, true)) {
                while (rs.next()) {
                    if (rs.getShort("TYPE") == DatabaseMetaData.tableIndexStatistic) continue;
                    String n = rs.getString("INDEX_NAME");
                    String col = rs.getString("COLUMN_NAME");
                    if (n == null || col == null || pk.contains(n)) continue;
                    t.add(table, n, !rs.getBoolean("NON_UNIQUE"), null, col, (long) rs.getShort("ORDINAL_POSITION"),
                        "D".equals(rs.getString("ASC_OR_DESC")));
                }
            }
        }
        return t;
    }

    /** 读一个绑定参数（线上格式见 Values.bind），元数据指令的参数都是文本。 */
    static String param(DataInputStream in) throws IOException {
        switch (in.readUnsignedByte()) {
            case 0: return null;
            case 1: return String.valueOf(in.readBoolean());
            case 2: return String.valueOf(in.readLong());
            case 3: return String.valueOf(in.readDouble());
            case 4: case 5: case 7: case 8: case 9: return Frame.str(in);
            case 6: { byte[] b = new byte[in.readInt()]; in.readFully(b); return new String(b, "UTF-8"); }
            default: throw new IOException("bad param tag");
        }
    }

    static void writeValue(Object v, Frame.Out o) throws IOException {
        if (v == null) o.d.writeByte(0);
        else if (v instanceof Boolean) { o.d.writeByte(1); o.d.writeBoolean((Boolean) v); }
        else if (v instanceof Long) { o.d.writeByte(2); o.d.writeLong((Long) v); }
        else { o.d.writeByte(5); o.str(v.toString()); }
    }
}
