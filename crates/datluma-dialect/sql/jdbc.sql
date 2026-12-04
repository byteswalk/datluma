-- 通用 JDBC 连接（用户自带驱动）：没有可用的系统表查询。每段是一条给桥接进程的指令 `--jdbc:名字 键=?`，
-- 参数按 ? 的顺序绑定，由 DatabaseMetaData 回答（bridge/src/datluma/bridge/Meta.java），结果列名与其他方言的
-- 模板相同。只有浏览需要的几种：schema、表、视图、列、主键和外键、索引。

-- 驱动括名字用的引号，反引号时按 MySQL 的写法括名字和分页
-- [variant_probe]
--jdbc:quote

-- [schemas]
--jdbc:schemas{% if filter %} filter={{ bind("filter") }}{% endif %}

-- [tables]
--jdbc:tables schema={{ bind("schema") }}{% if table %} table={{ bind("table") }}{% endif %}{% if filter %} filter={{ bind("filter") }}{% endif %}

-- [views]
--jdbc:views schema={{ bind("schema") }}{% if filter %} filter={{ bind("filter") }}{% endif %}

-- [columns]
--jdbc:columns schema={{ bind("schema") }}{% if table %} table={{ bind("table") }}{% endif %}

-- [keys]
--jdbc:keys schema={{ bind("schema") }}{% if table %} table={{ bind("table") }}{% endif %}

-- [indexes]
--jdbc:indexes schema={{ bind("schema") }}{% if table %} table={{ bind("table") }}{% endif %}
