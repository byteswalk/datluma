package datluma.bridge;

import java.io.*;
import java.sql.*;
import java.util.concurrent.*;

/** 一条数据库连接：请求在自己的线程上串行执行；取消由读帧线程直接调用，不排队。 */
final class Session {
    final long id;
    final Connection conn;
    final DataOutputStream out;
    final ExecutorService worker;
    volatile Statement current;
    private ResultSet rs;
    private int[] types;
    private String[] typeNames;
    private long lobLimit = 256 * 1024;
    /** 元数据指令的结果（通用 JDBC 连接），代替游标逐批取出。 */
    private Meta.Table table;
    private int tablePos;

    Session(long id, Connection conn, DataOutputStream out) {
        this.id = id;
        this.conn = conn;
        this.out = out;
        this.worker = Executors.newSingleThreadExecutor(r -> {
            Thread t = new Thread(r, "session-" + id);
            t.setDaemon(true);
            return t;
        });
    }

    void execute(long req, DataInputStream in) throws Exception {
        endExec();
        String sql = Frame.str(in);
        int n = in.readInt();
        if (sql.startsWith(Meta.PREFIX)) {
            meta(req, sql, n, in);
            return;
        }
        // 没有参数时不走预编译：语句可以是任何 DDL，也不能让驱动改写 { } 转义
        Statement p;
        boolean hasRs;
        if (n == 0) {
            p = conn.createStatement();
            current = p;
            p.setEscapeProcessing(false);
            hasRs = p.execute(sql);
        } else {
            PreparedStatement ps = conn.prepareStatement(sql);
            p = ps;
            current = ps;
            for (int i = 1; i <= n; i++) Values.bind(ps, i, in);
            hasRs = ps.execute();
        }
        Frame.Out o = new Frame.Out();
        if (!hasRs) {
            o.d.writeLong(Math.max(p.getUpdateCount(), 0));
            current = null;
            p.close();
            o.send(out, req, 131);
            return;
        }
        rs = p.getResultSet();
        ResultSetMetaData m = rs.getMetaData();
        int c = m.getColumnCount();
        types = new int[c];
        typeNames = new String[c];
        o.d.writeInt(c);
        for (int i = 1; i <= c; i++) {
            types[i - 1] = m.getColumnType(i);
            typeNames[i - 1] = m.getColumnTypeName(i);
            o.str(m.getColumnLabel(i));
            o.str(typeNames[i - 1]);
            int nullable = m.isNullable(i);
            o.d.writeByte(nullable == ResultSetMetaData.columnNoNulls ? 0 : nullable == ResultSetMetaData.columnNullable ? 1 : 2);
            o.d.writeByte(1); o.d.writeInt(m.getPrecision(i));
            o.d.writeByte(1); o.d.writeInt(m.getScale(i));
        }
        o.send(out, req, 130);
    }

    private void meta(long req, String sql, int n, DataInputStream in) throws Exception {
        java.util.List<String> params = new java.util.ArrayList<>();
        for (int i = 0; i < n; i++) params.add(Meta.param(in));
        Meta.Table t = Meta.run(conn, sql, params);
        Frame.Out o = new Frame.Out();
        if (t == null) {
            o.d.writeLong(0);
            o.send(out, req, 131);
            return;
        }
        table = t;
        tablePos = 0;
        o.d.writeInt(t.columns.length);
        for (int i = 0; i < t.columns.length; i++) {
            o.str(t.columns[i]);
            o.str(t.types[i]);
            o.d.writeByte(2);
            o.d.writeByte(0);
            o.d.writeByte(0);
        }
        o.send(out, req, 130);
    }

    void fetch(long req, int maxRows) throws Exception {
        Frame.Out o = new Frame.Out();
        if (table != null) {
            Frame.Out vals = new Frame.Out();
            int count = 0;
            for (int row = 0; row < maxRows && tablePos < table.rows.size(); row++) {
                for (Object v : table.rows.get(tablePos++)) {
                    Meta.writeValue(v, vals);
                    count++;
                }
            }
            boolean done = tablePos >= table.rows.size();
            o.d.writeBoolean(done);
            o.d.writeInt(count);
            o.d.write(vals.buf.toByteArray());
            if (done) endExec();
            o.send(out, req, 132);
            return;
        }
        if (rs == null) {
            o.d.writeBoolean(true); o.d.writeInt(0);
            o.send(out, req, 132);
            return;
        }
        Frame.Out vals = new Frame.Out();
        int count = 0;
        boolean done = false;
        for (int row = 0; row < maxRows; row++) {
            if (!rs.next()) { done = true; break; }
            for (int i = 0; i < types.length; i++) {
                Values.write(rs, i + 1, types[i], typeNames[i], lobLimit, vals);
                count++;
            }
        }
        o.d.writeBoolean(done);
        o.d.writeInt(count);
        o.d.write(vals.buf.toByteArray());
        if (done) endExec();
        o.send(out, req, 132);
    }

    void endExec() {
        try { if (rs != null) rs.close(); } catch (SQLException ignored) { }
        try { if (current != null) current.close(); } catch (SQLException ignored) { }
        rs = null;
        current = null;
        table = null;
    }

    void setLobLimit(long bytes) { lobLimit = bytes; }

    void cancel() throws SQLException {
        Statement s = current;
        if (s != null) s.cancel();
    }

    void close() throws SQLException {
        endExec();
        conn.close();
        worker.shutdown();
    }
}
