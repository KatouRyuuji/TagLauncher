use crate::models::{Item, ItemWithTags};
use crate::services::item_service::{item_from_row, ITEM_COLS, ITEM_COLS_I, ITEM_ORDER};
use crate::services::tag_service;
use rusqlite::Connection;

/// 搜索项目（支持文本 + 标签组合查询）。不含自动图标：
/// 图标涉及重 IO，由调用方在释放 DB 锁后用 item_service::fill_visuals 补齐。
pub fn search_items(
    conn: &Connection,
    query: &str,
    tag_ids: &[i64],
) -> Result<Vec<ItemWithTags>, String> {
    search_items_filtered(conn, query, tag_ids, true)
}

/// CLI 限量搜索：直接把 `type_filter` 与 `LIMIT` 下推至 SQLite 查询（避免在 50k 库上全表水合数万条对象与标签再截断）。
pub fn search_items_limited(
    conn: &Connection,
    query: &str,
    type_filter: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<ItemWithTags>, String> {
    if limit == Some(0) {
        return Ok(Vec::new());
    }
    let items: Vec<Item> = if query.is_empty() {
        query_all_items_limited(conn, type_filter, limit)?
    } else {
        query_items_by_text_limited(conn, query, type_filter, limit)?
    };
    tag_service::items_with_tags(conn, items)
}

fn query_all_items_limited(
    conn: &Connection,
    type_filter: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<Item>, String> {
    let mut sql = format!("SELECT {} FROM items", ITEM_COLS);
    let mut boxed: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(t) = type_filter {
        sql.push_str(" WHERE type = ?");
        boxed.push(Box::new(t.to_string()));
    }
    sql.push_str(&format!(" ORDER BY {}", ITEM_ORDER));
    if let Some(lim) = limit {
        sql.push_str(" LIMIT ?");
        boxed.push(Box::new(lim as i64));
    }
    let params: Vec<&dyn rusqlite::ToSql> = boxed.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let items = stmt
        .query_map(params.as_slice(), item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("query_all_items_limited"))
        .collect();
    Ok(items)
}

fn query_items_by_text_limited(
    conn: &Connection,
    query: &str,
    type_filter: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<Item>, String> {
    let search_query = format_fts_query(query);
    if search_query.is_empty() {
        return query_items_by_text_like_limited(conn, query, type_filter, limit);
    }
    let mut sql = format!(
        "SELECT {ITEM_COLS_I}
         FROM items i
         WHERE (i.id IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?1)
                OR i.name LIKE ?2 ESCAPE '\\'
                OR i.path LIKE ?2 ESCAPE '\\'
                OR i.alias LIKE ?2 ESCAPE '\\')"
    );
    let mut boxed: Vec<Box<dyn rusqlite::ToSql>> =
        vec![Box::new(search_query), Box::new(like_contains_pattern(query))];
    if let Some(t) = type_filter {
        sql.push_str(&format!(" AND i.type = ?{}", boxed.len() + 1));
        boxed.push(Box::new(t.to_string()));
    }
    sql.push_str(" ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name");
    if let Some(lim) = limit {
        sql.push_str(&format!(" LIMIT ?{}", boxed.len() + 1));
        boxed.push(Box::new(lim as i64));
    }
    let params: Vec<&dyn rusqlite::ToSql> = boxed.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Result<Vec<Item>, rusqlite::Error> = match stmt.query_map(params.as_slice(), item_from_row) {
        Ok(r) => r.collect(),
        Err(_) => return query_items_by_text_like_limited(conn, query, type_filter, limit),
    };
    match rows {
        // FTS 与 LIKE 已在 SQL 中取并集；仅在 MATCH 失败时整体回退 LIKE。
        Ok(items) => Ok(items),
        Err(_) => query_items_by_text_like_limited(conn, query, type_filter, limit),
    }
}

fn query_items_by_text_like_limited(
    conn: &Connection,
    query: &str,
    type_filter: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<Item>, String> {
    let search_query = like_contains_pattern(query);
    let mut sql = format!(
        "SELECT {} FROM items WHERE (name LIKE ?1 ESCAPE '\\' OR path LIKE ?1 ESCAPE '\\' OR alias LIKE ?1 ESCAPE '\\')",
        ITEM_COLS
    );
    let mut boxed: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(search_query)];
    if let Some(t) = type_filter {
        sql.push_str(&format!(" AND type = ?{}", boxed.len() + 1));
        boxed.push(Box::new(t.to_string()));
    }
    sql.push_str(&format!(" ORDER BY {}", ITEM_ORDER));
    if let Some(lim) = limit {
        sql.push_str(&format!(" LIMIT ?{}", boxed.len() + 1));
        boxed.push(Box::new(lim as i64));
    }
    let params: Vec<&dyn rusqlite::ToSql> = boxed.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let items = stmt
        .query_map(params.as_slice(), item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("query_items_by_text_like_limited"))
        .collect();
    Ok(items)
}

/// `include_descendants` 默认 true（选父含子）；false 时仅匹配直接标签。
pub fn search_items_filtered(
    conn: &Connection,
    query: &str,
    tag_ids: &[i64],
    include_descendants: bool,
) -> Result<Vec<ItemWithTags>, String> {
    let items: Vec<Item> = if query.is_empty() && tag_ids.is_empty() {
        query_all_items(conn)?
    } else if !query.is_empty() && tag_ids.is_empty() {
        query_items_by_text(conn, query)?
    } else if query.is_empty() && !tag_ids.is_empty() {
        query_items_by_tags(conn, tag_ids, include_descendants)?
    } else {
        query_items_by_text_and_tags(conn, query, tag_ids, include_descendants)?
    };

    tag_service::items_with_tags(conn, items)
}

fn query_all_items(conn: &Connection) -> Result<Vec<Item>, String> {
    let sql = format!("SELECT {} FROM items ORDER BY {}", ITEM_COLS, ITEM_ORDER);
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([], item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("query_all_items"))
        .collect();
    Ok(items)
}

fn query_items_by_text(conn: &Connection, query: &str) -> Result<Vec<Item>, String> {
    let search_query = format_fts_query(query);
    if search_query.is_empty() {
        return query_items_by_text_like(conn, query);
    }

    let sql = format!(
        "SELECT {ITEM_COLS_I}
         FROM items i
         WHERE (i.id IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?1)
                OR i.name LIKE ?2 ESCAPE '\\'
                OR i.path LIKE ?2 ESCAPE '\\'
                OR i.alias LIKE ?2 ESCAPE '\\')
         ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    // query_map 返回的是惰性迭代器，FTS 的 MATCH 运行期错误要在迭代取行时才会暴露，
    // 不能用 filter_map(|r| r.ok()) 吞掉（会把运行期错误变成空结果而不触发 LIKE 回退）。
    // 先整体 collect 成 Result，Err 时回退到 LIKE 路径。
    let rows: Result<Vec<Item>, rusqlite::Error> = match stmt.query_map([search_query, like_contains_pattern(query)], item_from_row)
    {
        Ok(rows) => rows.collect(),
        Err(_) => return query_items_by_text_like(conn, query),
    };
    match rows {
        Ok(items) => Ok(items),
        Err(_) => query_items_by_text_like(conn, query),
    }
}

/// LIKE 回退的"包含"匹配模式：转义用户输入中的 %/_（及转义符 \ 自身）后再包 %，
/// 避免通配符改变匹配语义（如搜 "100%" 原样会匹配任意含 "100" 的条目）。
/// 配合 SQL 侧的 ESCAPE '\' 子句生效。
fn like_contains_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for c in query.chars() {
        if c == '\\' || c == '%' || c == '_' {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

fn query_items_by_text_like(conn: &Connection, query: &str) -> Result<Vec<Item>, String> {
    let search_query = like_contains_pattern(query);
    let sql = format!(
        "SELECT {} FROM items WHERE name LIKE ?1 ESCAPE '\\' OR path LIKE ?1 ESCAPE '\\' OR alias LIKE ?1 ESCAPE '\\' ORDER BY {}",
        ITEM_COLS, ITEM_ORDER
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let items = stmt
        .query_map([search_query], item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("query_items_by_text_like"))
        .collect();
    Ok(items)
}

/// 为每个选中标签构建「对象拥有该标签或其任一后代」的 EXISTS 子句；
/// 多个选中标签之间为 AND（交集语义，但每个选中项并入其后代）。
/// 返回 (合并后的 WHERE 片段, 顺序参数)。
fn tag_group_clauses(
    conn: &Connection,
    tag_ids: &[i64],
    include_descendants: bool,
) -> Result<(String, Vec<i64>), String> {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<i64> = Vec::new();
    for &tid in tag_ids {
        // expand 至少含自身，不会为空
        let expanded = if include_descendants {
            tag_service::expand_with_descendants(conn, &[tid])?
        } else {
            vec![tid]
        };
        let ph = expanded.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.tag_id IN ({}))",
            ph
        ));
        params.extend(expanded);
    }
    Ok((clauses.join(" AND "), params))
}

fn query_items_by_tags(
    conn: &Connection,
    tag_ids: &[i64],
    include_descendants: bool,
) -> Result<Vec<Item>, String> {
    let (clause, group_params) = tag_group_clauses(conn, tag_ids, include_descendants)?;
    let sql = format!(
        "SELECT {ITEM_COLS_I}
         FROM items i
         WHERE {clause}
         ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let params: Vec<&dyn rusqlite::ToSql> = group_params
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();

    let items = stmt
        .query_map(params.as_slice(), item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("query_items_by_tags"))
        .collect();
    Ok(items)
}

fn query_items_by_text_and_tags(
    conn: &Connection,
    query: &str,
    tag_ids: &[i64],
    include_descendants: bool,
) -> Result<Vec<Item>, String> {
    let search_query = format_fts_query(query);
    if search_query.is_empty() {
        return query_items_by_text_and_tags_like(conn, query, tag_ids, include_descendants);
    }

    let (clause, group_params) = tag_group_clauses(conn, tag_ids, include_descendants)?;
    let sql = format!(
        "SELECT {ITEM_COLS_I}
         FROM items i
         WHERE (i.id IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?1)
                OR i.name LIKE ?2 ESCAPE '\\'
                OR i.path LIKE ?2 ESCAPE '\\'
                OR i.alias LIKE ?2 ESCAPE '\\')
         AND {clause}
         ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;

    let mut params_values: Vec<Box<dyn rusqlite::ToSql>> =
        vec![Box::new(search_query), Box::new(like_contains_pattern(query))];
    for id in group_params {
        params_values.push(Box::new(id));
    }
    let params: Vec<&dyn rusqlite::ToSql> = params_values.iter().map(|p| p.as_ref()).collect();

    // 同上：先整体 collect，MATCH 运行期错误才能被捕获并回退到 LIKE 路径。
    let rows: Result<Vec<Item>, rusqlite::Error> =
        match stmt.query_map(params.as_slice(), item_from_row) {
            Ok(rows) => rows.collect(),
            Err(_) => return query_items_by_text_and_tags_like(conn, query, tag_ids, include_descendants),
        };
    match rows {
        Ok(items) => Ok(items),
        Err(_) => query_items_by_text_and_tags_like(conn, query, tag_ids, include_descendants),
    }
}

fn query_items_by_text_and_tags_like(
    conn: &Connection,
    query: &str,
    tag_ids: &[i64],
    include_descendants: bool,
) -> Result<Vec<Item>, String> {
    let search_query = like_contains_pattern(query);
    let (clause, group_params) = tag_group_clauses(conn, tag_ids, include_descendants)?;
    let sql = format!(
        "SELECT {ITEM_COLS_I}
         FROM items i
         WHERE (i.name LIKE ?1 ESCAPE '\\' OR i.path LIKE ?1 ESCAPE '\\' OR i.alias LIKE ?1 ESCAPE '\\')
         AND {clause}
         ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;

    let mut params_values: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(search_query)];
    for id in group_params {
        params_values.push(Box::new(id));
    }
    let params: Vec<&dyn rusqlite::ToSql> = params_values.iter().map(|p| p.as_ref()).collect();

    let items = stmt
        .query_map(params.as_slice(), item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log(
            "query_items_by_text_and_tags_like",
        ))
        .collect();
    Ok(items)
}

fn format_fts_query(query: &str) -> String {
    query
        .split_whitespace()
        .map(|part| {
            let escaped = part.replace('"', "\"\"");
            format!("\"{}\"*", escaped)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema;
    use rusqlite::{params, Connection};

    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch("PRAGMA foreign_keys = ON;").expect("enable foreign keys");
        schema::create_tables(&conn).expect("create tables");
        conn
    }

    fn insert_item(conn: &Connection, name: &str, path: &str) -> i64 {
        conn.execute(
            "INSERT INTO items (name, path, type) VALUES (?1, ?2, 'exe')",
            params![name, path],
        )
        .expect("insert item");
        conn.last_insert_rowid()
    }

    #[test]
    fn fts_search_handles_windows_path_symbols() {
        let conn = setup_conn();
        insert_item(&conn, "foo-bar.exe", r#"D:\Game Lib\foo-bar.exe"#);

        let items = query_items_by_text(&conn, r#"D:\Game Lib\foo-bar.exe"#)
            .expect("search should not fail on path symbols");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "foo-bar.exe");
    }

    #[test]
    fn fts_search_handles_chinese_text() {
        let conn = setup_conn();
        insert_item(&conn, "测试工具", r#"D:\工具\测试工具.exe"#);

        let items = query_items_by_text(&conn, "测试").expect("search chinese text");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "测试工具");
    }

    #[test]
    fn alias_is_searchable_without_changing_disk_name() {
        let conn = setup_conn();
        let id = insert_item(&conn, "setup.exe", r#"D:\Tools\setup.exe"#);
        insert_item(&conn, "other.exe", r#"D:\Tools\other.exe"#);
        crate::services::item_service::set_item_alias(&conn, id, "  安装器  ").expect("set alias");

        let items = query_items_by_text(&conn, "安装").expect("search alias");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "setup.exe", "磁盘名不变");
        assert_eq!(items[0].alias.as_deref(), Some("安装器"), "首尾空白去除");

        let like = query_items_by_text_like(&conn, "安装").expect("like alias");
        assert_eq!(like.len(), 1);
        // 带标签筛选的两条路径（FTS / LIKE）也要命中别名（空标签列表不走这里，由 search_items 分流）
        conn.execute("INSERT INTO tags (id, name) VALUES (1, '工具')", [])
            .expect("insert tag");
        conn.execute(
            "INSERT INTO item_tags (item_id, tag_id) VALUES (?1, 1)",
            params![id],
        )
        .expect("tag item");
        let tagged =
            query_items_by_text_and_tags_like(&conn, "安装", &[1], false).expect("tagged like alias");
        assert_eq!(tagged.len(), 1);
        let tagged_fts =
            query_items_by_text_and_tags(&conn, "安装", &[1], false).expect("tagged fts alias");
        assert_eq!(tagged_fts.len(), 1);

        crate::services::item_service::set_item_alias(&conn, id, "   ").expect("clear alias");
        assert!(query_items_by_text(&conn, "安装").unwrap().is_empty(), "清除后不再命中");
        assert!(crate::services::item_service::set_item_alias(&conn, id, "a\nb").is_err(), "拒绝换行");
        assert!(crate::services::item_service::set_item_alias(&conn, id, &"长".repeat(121)).is_err(), "超长报错不截断");
        assert!(crate::services::item_service::set_item_alias(&conn, 9999, "x").is_err(), "不存在的对象报错");
    }

    #[test]
    fn empty_query_returns_all_items() {
        let conn = setup_conn();
        insert_item(&conn, "Alpha", r#"D:\Alpha.exe"#);
        insert_item(&conn, "Beta", r#"D:\Beta.exe"#);

        let items = query_all_items(&conn).expect("query all items");

        assert_eq!(items.len(), 2);
    }

    #[test]
    fn text_and_tags_falls_back_for_special_symbols() {
        let conn = setup_conn();
        let item_id = insert_item(&conn, "foo(bar).exe", r#"D:\foo(bar).exe"#);
        conn.execute("INSERT INTO tags (name, color) VALUES ('工具', '#fff')", [])
            .expect("insert tag");
        let tag_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO item_tags (item_id, tag_id) VALUES (?1, ?2)",
            params![item_id, tag_id],
        )
        .expect("link tag");

        let items = query_items_by_text_and_tags(&conn, "foo(bar)", &[tag_id], true)
            .expect("search text and tags");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "foo(bar).exe");
    }

    #[test]
    fn like_fallback_escapes_wildcards() {
        let conn = setup_conn();
        insert_item(&conn, "100% 完成.exe", r"D:\100% 完成.exe");
        insert_item(&conn, "1000.exe", r"D:\1000.exe");
        insert_item(&conn, "a_b.exe", r"D:\a_b.exe");
        insert_item(&conn, "axb.exe", r"D:\axb.exe");

        // "%" 按字面匹配，不再当通配符
        let items = query_items_by_text_like(&conn, "100%").expect("like %");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "100% 完成.exe");

        // "_" 按字面匹配
        let items = query_items_by_text_like(&conn, "a_b").expect("like _");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "a_b.exe");
    }

    #[test]
    fn tag_filters_use_and_semantics() {
        let conn = setup_conn();
        let alpha_id = insert_item(&conn, "Alpha", r#"D:\Alpha.exe"#);
        let beta_id = insert_item(&conn, "Beta", r#"D:\Beta.exe"#);

        conn.execute("INSERT INTO tags (name, color) VALUES ('工具', '#fff')", [])
            .expect("insert tag");
        let tool_tag_id = conn.last_insert_rowid();
        conn.execute("INSERT INTO tags (name, color) VALUES ('游戏', '#fff')", [])
            .expect("insert tag");
        let game_tag_id = conn.last_insert_rowid();

        for (item_id, tag_id) in [
            (alpha_id, tool_tag_id),
            (alpha_id, game_tag_id),
            (beta_id, tool_tag_id),
        ] {
            conn.execute(
                "INSERT INTO item_tags (item_id, tag_id) VALUES (?1, ?2)",
                params![item_id, tag_id],
            )
            .expect("link tag");
        }

        let items = query_items_by_tags(&conn, &[tool_tag_id, game_tag_id], true)
            .expect("query items by tags");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Alpha");
    }

    #[test]
    fn selecting_parent_tag_includes_child_tagged_items() {
        let conn = setup_conn();
        let game = insert_item(&conn, "GameA", r"D:\GameA.exe");
        let _tool = insert_item(&conn, "ToolB", r"D:\ToolB.exe");

        // 标签层级：娱乐(父) → 游戏(子)
        conn.execute("INSERT INTO tags (name,color) VALUES ('娱乐','#fff')", [])
            .unwrap();
        let ent = conn.last_insert_rowid();
        conn.execute("INSERT INTO tags (name,color) VALUES ('游戏','#fff')", [])
            .unwrap();
        let g = conn.last_insert_rowid();
        crate::services::tag_service::add_tag_relation(&conn, ent, g).unwrap();

        // GameA 仅打"游戏"标签
        conn.execute(
            "INSERT INTO item_tags (item_id, tag_id) VALUES (?1, ?2)",
            params![game, g],
        )
        .unwrap();

        // 选父标签"娱乐"应并入子标签"游戏"的对象 GameA（集合包含语义）
        let items = query_items_by_tags(&conn, &[ent], true).expect("by parent tag");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "GameA");

        let direct = query_items_by_tags(&conn, &[ent], false).expect("direct only");
        assert!(direct.is_empty(), "仅直接标签不应命中只打了子标签的对象");
    }

    #[test]
    fn mixed_prefix_and_substring_hits_are_unioned_in_all_search_paths() {
        let conn = setup_conn();
        let prefix = insert_item(&conn, "Tool.exe", r"D:\Apps\Tool.exe");
        let suffix = insert_item(&conn, "GammaTool.exe", r"D:\Apps\GammaTool.exe");
        let other = insert_item(&conn, "AlphaTool.exe", r"D:\Apps\AlphaTool.exe");
        conn.execute("INSERT INTO tags (id, name) VALUES (1, '工具')", [])
            .unwrap();
        for id in [prefix, suffix, other] {
            conn.execute("INSERT INTO item_tags (item_id, tag_id) VALUES (?1, 1)", [id])
                .unwrap();
        }

        let limited = search_items_limited(&conn, "Tool", Some("exe"), Some(10)).unwrap();
        let mut limited_ids: Vec<i64> = limited.iter().map(|it| it.item.id).collect();
        limited_ids.sort_unstable();
        let expected = vec![prefix, suffix, other];
        assert_eq!(limited_ids, expected);

        let plain = query_items_by_text(&conn, "Tool").unwrap();
        let mut plain_ids: Vec<i64> = plain.iter().map(|it| it.id).collect();
        plain_ids.sort_unstable();
        assert_eq!(plain_ids, expected);

        let tagged = query_items_by_text_and_tags(&conn, "Tool", &[1], false).unwrap();
        let mut tagged_ids: Vec<i64> = tagged.iter().map(|it| it.id).collect();
        tagged_ids.sort_unstable();
        assert_eq!(tagged_ids, expected);
    }

    #[test]
    fn cli_limited_search_handles_substrings_chinese_suffix_and_wildcards() {
        let conn = setup_conn();
        insert_item(&conn, "AlphaTool.exe", r"/Users/alice/Apps/AlphaTool.exe");
        let fav = insert_item(&conn, "GammaTool.exe", r"/Users/alice/Apps/GammaTool.exe");
        insert_item(&conn, "年度财务报表.xlsx", r"/Users/alice/Docs/年度财务报表.xlsx");
        insert_item(&conn, "100% 完成.exe", r"/Users/alice/Apps/100% 完成.exe");
        conn.execute("UPDATE items SET is_favorite = 1 WHERE id = ?1", [fav])
            .unwrap();

        // CamelCase 词尾子串 + type_filter + limit 下推（收藏优先）
        let hits = search_items_limited(&conn, "Tool", Some("exe"), Some(1)).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, fav);

        // 中文词中/词尾子串（FTS5 unicode61 单整词无前缀命中，回退 LIKE 命中）
        let cn_hits = search_items_limited(&conn, "财务报表", None, Some(5)).unwrap();
        assert_eq!(cn_hits.len(), 1);
        assert_eq!(cn_hits[0].item.name, "年度财务报表.xlsx");

        // 通配符 % 字面转义校验（验证 ESCAPE '\\' 在 SQL 层为合法单字符反斜杠）
        let pct_hits = search_items_limited(&conn, "100%", Some("exe"), Some(5)).unwrap();
        assert_eq!(pct_hits.len(), 1);
        assert_eq!(pct_hits[0].item.name, "100% 完成.exe");
    }
}
