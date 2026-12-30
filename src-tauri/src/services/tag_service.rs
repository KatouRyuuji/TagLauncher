use crate::models::{Item, ItemWithTags, Tag};
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

/// 查询指定项目关联的所有标签
#[cfg(test)]
pub fn get_item_tags(conn: &Connection, item_id: i64) -> Result<Vec<Tag>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT t.id, t.name, t.color, t.sort_order FROM tags t
             INNER JOIN item_tags it ON t.id = it.tag_id
             WHERE it.item_id = ?1
             ORDER BY it.position, t.name",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map([item_id], |row| {
            Ok(Tag {
                id: row.get(0)?,
                name: row.get(1)?,
                color: row.get(2)?,
                sort_order: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut tags = Vec::new();
    for row in rows {
        tags.push(row.map_err(|e| e.to_string())?);
    }
    Ok(tags)
}

/// 批量为项目列表附加标签信息
pub fn items_with_tags(conn: &Connection, items: Vec<Item>) -> Result<Vec<ItemWithTags>, String> {
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let item_ids = items.iter().map(|item| item.id).collect::<Vec<_>>();
    let tags_by_item = get_tags_for_items(conn, &item_ids)?;

    let mut result = Vec::with_capacity(items.len());
    for item in items {
        let tags = tags_by_item.get(&item.id).cloned().unwrap_or_default();
        result.push(ItemWithTags { item, tags });
    }
    Ok(result)
}

fn get_tags_for_items(
    conn: &Connection,
    item_ids: &[i64],
) -> Result<HashMap<i64, Vec<Tag>>, String> {
    if item_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let mut tags_by_item: HashMap<i64, Vec<Tag>> = HashMap::new();

    for chunk in item_ids.chunks(crate::services::item_service::IN_CHUNK) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT it.item_id, t.id, t.name, t.color, t.sort_order
             FROM item_tags it
             INNER JOIN tags t ON t.id = it.tag_id
             WHERE it.item_id IN ({})
             ORDER BY it.item_id, it.position, t.name",
            placeholders,
        );
        let params = chunk
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect::<Vec<_>>();
        let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params.as_slice(), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    Tag {
                        id: row.get(1)?,
                        name: row.get(2)?,
                        color: row.get(3)?,
                        sort_order: row.get(4)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;

        for row in rows {
            let (item_id, tag) = row.map_err(|e| e.to_string())?;
            tags_by_item.entry(item_id).or_default().push(tag);
        }
    }

    Ok(tags_by_item)
}

/// 获取所有标签
pub fn get_tags(conn: &Connection) -> Result<Vec<Tag>, String> {
    let mut stmt = conn
        .prepare("SELECT id, name, color, sort_order FROM tags ORDER BY sort_order, name")
        .map_err(|e| e.to_string())?;

    let tags = stmt
        .query_map([], |row| {
            Ok(Tag {
                id: row.get(0)?,
                name: row.get(1)?,
                color: row.get(2)?,
                sort_order: row.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("get_tags"))
        .collect();

    Ok(tags)
}

/// 把 SQLite 错误映射为用户可读文案：UNIQUE 冲突（tags.name 唯一）转为明确提示，
/// 其余错误保留原始消息。add/update 共用，避免前端拿到 "UNIQUE constraint failed" 原文。
fn friendly_name_err(e: rusqlite::Error) -> String {
    let msg = e.to_string();
    if msg.contains("UNIQUE constraint failed") {
        "已存在同名标签，请换一个名称".to_string()
    } else {
        msg
    }
}

/// 新建标签
pub fn add_tag(conn: &Connection, name: &str, color: &str) -> Result<Tag, String> {
    crate::db::ensure_writes_allowed()?;
    // 校验与落库统一使用 trim 后的值：否则 " 工具 " 校验通过却按原样落库，
    // 与已有 "工具" 判定为不同名（UNIQUE 按原始字节比较）
    let name = name.trim();
    if name.is_empty() {
        return Err("标签名称不能为空".to_string());
    }
    // 新建排在末尾
    let sort_order: i64 = conn
        .query_row("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM tags", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO tags (name, color, sort_order) VALUES (?1, ?2, ?3)",
        params![name, color, sort_order],
    )
    .map_err(friendly_name_err)?;

    let id = conn.last_insert_rowid();
    Ok(Tag {
        id,
        name: name.to_string(),
        color: color.to_string(),
        sort_order,
    })
}

/// 按给定 id 顺序写入标签的手动顺序（1 起），单事务；不在列表中的标签不变。
pub fn reorder_tags(conn: &Connection, ids: &[i64]) -> Result<(), String> {
    write_sort_order(conn, "tags", ids)
}

/// 侧栏排序共用：`table` 只接受 tags / cabinets。
pub(crate) fn write_sort_order(conn: &Connection, table: &str, ids: &[i64]) -> Result<(), String> {
    debug_assert!(table == "tags" || table == "cabinets");
    crate::db::ensure_writes_allowed()?;
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    {
        let mut stmt = tx
            .prepare(&format!("UPDATE {table} SET sort_order = ?1 WHERE id = ?2"))
            .map_err(|e| e.to_string())?;
        for (idx, id) in ids.iter().enumerate() {
            stmt.execute(params![idx as i64 + 1, id])
                .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())
}

/// 更新标签
pub fn update_tag(conn: &Connection, id: i64, name: &str, color: &str) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    // 与 add_tag 同一口径：trim 后落库，空名拒绝
    let name = name.trim();
    if name.is_empty() {
        return Err("标签名称不能为空".to_string());
    }
    let affected = conn
        .execute(
            "UPDATE tags SET name = ?1, color = ?2 WHERE id = ?3",
            params![name, color, id],
        )
        .map_err(friendly_name_err)?;
    // 与 update_item_icon 同一口径：id 不存在时明确报错，不静默成功
    if affected == 0 {
        return Err(format!("标签不存在（id {}），可能已被删除", id));
    }
    Ok(())
}

/// 删除标签
pub fn remove_tag(conn: &Connection, id: i64) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let affected = conn
        .execute("DELETE FROM tags WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    if affected == 0 {
        return Err(format!("标签不存在（id {}），可能已被删除", id));
    }
    Ok(())
}

/// 写入已校验的对象标签，保留标签顺序并去重，由调用方的事务保证原子性。
fn set_item_tags_core(conn: &Connection, item_id: i64, tag_ids: &[i64]) -> Result<(), String> {
    // 入口去重（保序）：前端合并视图等路径可能带上重复 tag_id，
    // 重复值会撞 item_tags 主键，抛裸 UNIQUE 错误
    let mut seen = HashSet::new();
    let tag_ids: Vec<i64> = tag_ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect();

    conn.prepare_cached("DELETE FROM item_tags WHERE item_id = ?1")
        .map_err(|e| e.to_string())?
        .execute([item_id])
        .map_err(|e| e.to_string())?;

    let mut insert = conn.prepare_cached("INSERT INTO item_tags (item_id, tag_id, position) VALUES (?1, ?2, ?3)")
        .map_err(|e| e.to_string())?;
    for (position, tag_id) in tag_ids.iter().enumerate() {
        insert.execute(params![item_id, *tag_id, position as i64])
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 设置项目的标签列表（全量替换）
pub fn set_item_tags(conn: &Connection, item_id: i64, tag_ids: &[i64]) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    // 用事务把 DELETE + 全部 INSERT 包成原子操作：中途任一失败整体回滚，
    // 避免出现"删光旧标签但只写入部分新标签"导致对象标签丢失的情况。
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    ensure_exists(&tx, "items", item_id, "对象")?;
    ensure_ids_exist(&tx, "tags", tag_ids, "标签")?;
    set_item_tags_core(&tx, item_id, tag_ids)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// 批量设置多个对象的标签（整批一个事务，原子）。
pub fn set_many_item_tags(conn: &Connection, changes: &[(i64, Vec<i64>)]) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    let item_ids = changes.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    let tag_ids = changes.iter().flat_map(|(_, ids)| ids.iter().copied()).collect::<Vec<_>>();
    ensure_ids_exist(&tx, "items", &item_ids, "对象")?;
    ensure_ids_exist(&tx, "tags", &tag_ids, "标签")?;
    for (item_id, tag_ids) in changes {
        set_item_tags_core(&tx, *item_id, tag_ids)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────
// 标签层级关系（DAG，多继承）
//
// 标签是集合，父标签是子标签的超集；一个标签可有多个父标签。
// 选中某标签筛选时，并入其所有后代标签的对象（见 expand_with_descendants）。
// 关系图必须无环，环的预防在 add_tag_relation 完成。
// ─────────────────────────────────────────────────────────────────────────

/// 获取所有父子关系边 (parent_id, child_id)。
pub fn get_tag_relations(conn: &Connection) -> Result<Vec<(i64, i64)>, String> {
    let mut stmt = conn
        .prepare("SELECT parent_id, child_id FROM tag_relations")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| e.to_string())?;
    Ok(rows
        .filter_map(crate::services::item_service::skip_err_with_log("get_tag_relations"))
        .collect())
}

/// 某标签的所有后代集合（沿 child 边闭包，含传入节点自身）。
/// 用递归 CTE 一次查询完成（与 expand_with_descendants 一致），UNION 天然去重并终止潜在环。
fn descendants_of(conn: &Connection, id: i64) -> Result<HashSet<i64>, String> {
    let mut stmt = conn
        .prepare(
            "WITH RECURSIVE descendants(id) AS (
                SELECT ?1
                UNION
                SELECT tr.child_id FROM tag_relations tr JOIN descendants d ON tr.parent_id = d.id
             )
             SELECT id FROM descendants",
        )
        .map_err(|e| e.to_string())?;
    let seen = stmt
        .query_map([id], |r| r.get::<_, i64>(0))
        .map_err(|e| e.to_string())?
        .filter_map(crate::services::item_service::skip_err_with_log("descendants_of"))
        .collect();
    Ok(seen)
}

/// 校验标签/对象存在，给出友好文案：避免把裸 FOREIGN KEY constraint failed 抛给前端
/// （与 add/update 的 friendly_name_err 同一取向：约束错误翻译为用户可读提示）。
/// pub(crate) 供 cabinet_service 复用同一模式（cabinet_items 的 FK 校验）。
pub(crate) fn ensure_exists(conn: &Connection, table: &str, id: i64, label: &str) -> Result<(), String> {
    // table 为代码内常量（"tags"/"items"），非用户输入，format! 拼接无注入风险
    let exists: bool = conn
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {} WHERE id = ?1)", table),
            [id],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .map_err(|e| e.to_string())?;
    if !exists {
        return Err(format!("{}不存在（id {}），可能已被删除", label, id));
    }
    Ok(())
}

/// 写入直接标签，保留已有标签与顺序（导入上下文用，避免重复导入全量覆盖）。
pub(crate) fn add_item_tags_keep_existing(
    conn: &Connection,
    item_id: i64,
    tag_ids: &[i64],
) -> Result<(), String> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let mut insert = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO item_tags (item_id, tag_id, position)
             VALUES (?1, ?2, (SELECT COALESCE(MAX(position), -1) + 1 FROM item_tags WHERE item_id = ?1))",
        )
        .map_err(|e| e.to_string())?;
    for tag_id in tag_ids {
        insert
            .execute(params![item_id, *tag_id])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 返回仍存在的 id（保序去重）；缺失的跳过，不把整批导入打成失败。
pub(crate) fn existing_ids(conn: &Connection, table: &str, ids: &[i64]) -> Result<Vec<i64>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    let unique: Vec<i64> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    let mut existing = HashSet::new();
    for chunk in unique.chunks(crate::services::item_service::IN_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let mut stmt = conn
            .prepare_cached(&format!("SELECT id FROM {table} WHERE id IN ({placeholders})"))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(chunk), |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;
        for row in rows {
            existing.insert(row.map_err(|e| e.to_string())?);
        }
    }
    Ok(unique.into_iter().filter(|id| existing.contains(id)).collect())
}

/// 批量校验代码指定表中的 id，每个唯一 id 仅查询一次，错误保持输入顺序。
pub(crate) fn ensure_ids_exist(conn: &Connection, table: &str, ids: &[i64], label: &str) -> Result<(), String> {
    let mut seen = HashSet::new();
    let unique = ids.iter().copied().filter(|id| seen.insert(*id)).collect::<Vec<_>>();
    for chunk in unique.chunks(crate::services::item_service::IN_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let mut stmt = conn.prepare_cached(&format!("SELECT id FROM {table} WHERE id IN ({placeholders})"))
            .map_err(|e| e.to_string())?;
        let existing = stmt.query_map(rusqlite::params_from_iter(chunk), |row| row.get::<_, i64>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(|e| e.to_string())?;
        if let Some(id) = chunk.iter().find(|id| !existing.contains(id)) {
            return Err(format!("{label}不存在（id {id}），可能已被删除"));
        }
    }
    Ok(())
}

/// 新增父子关系：禁止自环；禁止形成环（parent 已是 child 的后代时拒绝）；重复添加幂等。
pub fn add_tag_relation(conn: &Connection, parent_id: i64, child_id: i64) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    if parent_id == child_id {
        return Err("标签不能成为自己的父级".to_string());
    }
    let tx = crate::db::write_tx(conn).map_err(|e| e.to_string())?;
    ensure_exists(&tx, "tags", parent_id, "父标签")?;
    ensure_exists(&tx, "tags", child_id, "子标签")?;
    // 若 parent 已在 child 的后代集合中，新增 parent→child 会成环。
    if descendants_of(&tx, child_id)?.contains(&parent_id) {
        return Err("该关系会形成循环（父标签已是子标签的后代）".to_string());
    }
    tx.execute(
        "INSERT OR IGNORE INTO tag_relations (parent_id, child_id) VALUES (?1, ?2)",
        params![parent_id, child_id],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// 拖动改层级（F14）：把 `child` 从父级 `from` 挪到 `to`，一个事务内完成。
/// - `from = None, to = Some(p)`：加边（多父，保留原有父级）；
/// - `from = Some(q), to = Some(p)`：换边（删 q→child、加 p→child）；
/// - `from = Some(q), to = None`：移到顶层（只删 q→child；仍有其他父级时它留在那些父级下）。
/// 校验与 [`add_tag_relation`] 相同（自环、成环、存在性）；`from` 边必须存在（界面数据过期时拒绝，不做半步）。
pub fn move_tag_parent(
    conn: &Connection,
    child_id: i64,
    from_parent_id: Option<i64>,
    to_parent_id: Option<i64>,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    if from_parent_id == to_parent_id {
        return Ok(());
    }
    let tx = crate::db::write_tx(conn).map_err(|e| e.to_string())?;
    ensure_exists(&tx, "tags", child_id, "子标签")?;
    if let Some(to) = to_parent_id {
        if to == child_id {
            return Err("标签不能成为自己的父级".to_string());
        }
        ensure_exists(&tx, "tags", to, "父标签")?;
        // 删 from→child 不改变 child 的后代集合，所以先删后加与先查后改等价
        if descendants_of(&tx, child_id)?.contains(&to) {
            return Err("该关系会形成循环（目标标签是被拖标签的后代）".to_string());
        }
    }
    if let Some(from) = from_parent_id {
        let n = tx
            .execute(
                "DELETE FROM tag_relations WHERE parent_id = ?1 AND child_id = ?2",
                params![from, child_id],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("原父子关系已不存在，请刷新后重试".to_string());
        }
    }
    if let Some(to) = to_parent_id {
        tx.execute(
            "INSERT OR IGNORE INTO tag_relations (parent_id, child_id) VALUES (?1, ?2)",
            params![to, child_id],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// 删除父子关系。
pub fn remove_tag_relation(conn: &Connection, parent_id: i64, child_id: i64) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    conn.execute(
        "DELETE FROM tag_relations WHERE parent_id = ?1 AND child_id = ?2",
        params![parent_id, child_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 把给定标签集合展开为「自身 + 所有后代」（递归闭包）。用于按父标签筛选时并入后代对象。
/// 分块执行以避免触发 SQLite 复合查询上限（`SQLITE_MAX_COMPOUND_SELECT = 500`）。
pub fn expand_with_descendants(conn: &Connection, ids: &[i64]) -> Result<Vec<i64>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::with_capacity(ids.len());
    let mut out = Vec::with_capacity(ids.len());
    // 递归 CTE 本身占 1 个 UNION 分支，单块不超过 250 以远离 SQLITE_MAX_COMPOUND_SELECT(500)
    for chunk in ids.chunks(250) {
        let seed = chunk.iter().map(|_| "SELECT ?").collect::<Vec<_>>().join(" UNION ");
        // UNION（去重）天然终止潜在环；正常情况下 DAG 无环。
        let sql = format!(
            "WITH RECURSIVE descendants(id) AS (
                {seed}
                UNION
                SELECT tr.child_id FROM tag_relations tr JOIN descendants d ON tr.parent_id = d.id
             )
             SELECT id FROM descendants"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let params: Vec<&dyn rusqlite::ToSql> =
            chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
        let rows = stmt
            .query_map(params.as_slice(), |r| r.get::<_, i64>(0))
            .map_err(|e| e.to_string())?;
        for id in rows.filter_map(crate::services::item_service::skip_err_with_log(
            "expand_with_descendants",
        )) {
            if seen.insert(id) {
                out.push(id);
            }
        }
    }
    Ok(out)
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

    #[test]
    fn item_tags_keep_saved_order() {
        let conn = setup_conn();
        conn.execute(
            "INSERT INTO items (name, path, type) VALUES ('Item', 'D:\\Item.exe', 'exe')",
            [],
        )
        .expect("insert item");
        let item_id = conn.last_insert_rowid();

        for name in ["Alpha", "Beta", "Gamma"] {
            conn.execute(
                "INSERT INTO tags (name, color) VALUES (?1, '#fff')",
                params![name],
            )
            .expect("insert tag");
        }

        let tags = get_tags(&conn).expect("get tags");
        let alpha_id = tags.iter().find(|tag| tag.name == "Alpha").expect("alpha").id;
        let beta_id = tags.iter().find(|tag| tag.name == "Beta").expect("beta").id;
        let gamma_id = tags.iter().find(|tag| tag.name == "Gamma").expect("gamma").id;

        set_item_tags(&conn, item_id, &[gamma_id, alpha_id, beta_id]).expect("set tags");
        let item_tags = get_item_tags(&conn, item_id).expect("get item tags");
        let names: Vec<&str> = item_tags.iter().map(|tag| tag.name.as_str()).collect();

        assert_eq!(names, vec!["Gamma", "Alpha", "Beta"]);
    }

    #[test]
    fn set_many_item_tags_applies_all_changes_atomically() {
        let conn = setup_conn();
        for name in ["I1", "I2"] {
            conn.execute(
                "INSERT INTO items (name, path, type) VALUES (?1, ?1, 'exe')",
                params![name],
            )
            .unwrap();
        }
        let i1: i64 = conn.query_row("SELECT id FROM items WHERE name='I1'", [], |r| r.get(0)).unwrap();
        let i2: i64 = conn.query_row("SELECT id FROM items WHERE name='I2'", [], |r| r.get(0)).unwrap();
        for name in ["T1", "T2"] {
            conn.execute("INSERT INTO tags (name, color) VALUES (?1, '#fff')", params![name]).unwrap();
        }
        let t1: i64 = conn.query_row("SELECT id FROM tags WHERE name='T1'", [], |r| r.get(0)).unwrap();
        let t2: i64 = conn.query_row("SELECT id FROM tags WHERE name='T2'", [], |r| r.get(0)).unwrap();

        set_many_item_tags(&conn, &[(i1, vec![t1, t2]), (i2, vec![t2])]).expect("set many");

        assert_eq!(get_item_tags(&conn, i1).unwrap().len(), 2);
        let i2_tags = get_item_tags(&conn, i2).unwrap();
        assert_eq!(i2_tags.len(), 1);
        assert_eq!(i2_tags[0].name, "T2");
    }

    fn tag_id(conn: &Connection, name: &str) -> i64 {
        conn.query_row("SELECT id FROM tags WHERE name=?1", params![name], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn duplicate_tag_name_returns_friendly_error() {
        let conn = setup_conn();
        add_tag(&conn, "工具", "#fff").expect("first add");
        let err = add_tag(&conn, "工具", "#000").expect_err("duplicate should fail");
        assert_eq!(err, "已存在同名标签，请换一个名称", "UNIQUE 冲突应映射为友好文案");

        // 改名撞已有名同样友好
        let other = add_tag(&conn, "游戏", "#fff").expect("second add");
        let err = update_tag(&conn, other.id, "工具", "#fff").expect_err("rename clash");
        assert_eq!(err, "已存在同名标签，请换一个名称");
    }

    #[test]
    fn move_tag_parent_adds_moves_detaches_and_rejects_cycles() {
        let conn = setup_conn();
        for n in ["a", "b", "c", "d"] {
            conn.execute("INSERT INTO tags (name,color) VALUES (?1,'#fff')", params![n]).unwrap();
        }
        let (a, b, c, d) = (tag_id(&conn, "a"), tag_id(&conn, "b"), tag_id(&conn, "c"), tag_id(&conn, "d"));
        let edges = |conn: &Connection| {
            let mut e = get_tag_relations(conn).unwrap();
            e.sort();
            e
        };
        add_tag_relation(&conn, a, c).unwrap();
        add_tag_relation(&conn, c, d).unwrap();
        // 加边 = 多父：c 同时在 a、b 下
        move_tag_parent(&conn, c, None, Some(b)).unwrap();
        assert_eq!(edges(&conn), {
            let mut w = vec![(a, c), (b, c), (c, d)];
            w.sort();
            w
        });
        // 成环：c 拖到自己的后代 d 下；自环；失败不改任何边
        let before = edges(&conn);
        assert!(move_tag_parent(&conn, c, Some(a), Some(d)).unwrap_err().contains("循环"));
        assert!(move_tag_parent(&conn, c, None, Some(c)).is_err());
        assert_eq!(edges(&conn), before, "失败时整体回滚");
        // 换边：c 从 a 挪到 d 的兄弟位置——这里挪到 b 已有，等价于只删 a→c
        move_tag_parent(&conn, c, Some(a), Some(b)).unwrap();
        assert_eq!(edges(&conn), {
            let mut w = vec![(b, c), (c, d)];
            w.sort();
            w
        });
        // 原边不存在：拒绝且不加新边
        assert!(move_tag_parent(&conn, c, Some(a), Some(d)).is_err());
        assert!(move_tag_parent(&conn, d, Some(a), Some(b)).unwrap_err().contains("不存在"));
        assert_eq!(edges(&conn), {
            let mut w = vec![(b, c), (c, d)];
            w.sort();
            w
        });
        // 换边到新父
        move_tag_parent(&conn, d, Some(c), Some(a)).unwrap();
        // 移到顶层
        move_tag_parent(&conn, c, Some(b), None).unwrap();
        assert_eq!(edges(&conn), vec![(a, d)]);
        // 同父 = 无操作
        move_tag_parent(&conn, d, Some(a), Some(a)).unwrap();
        assert_eq!(edges(&conn), vec![(a, d)]);
    }

    #[test]
    fn tag_relations_expand_and_prevent_cycles() {
        let conn = setup_conn();
        for n in ["a", "b", "c"] {
            conn.execute("INSERT INTO tags (name,color) VALUES (?1,'#fff')", params![n]).unwrap();
        }
        let (a, b, c) = (tag_id(&conn, "a"), tag_id(&conn, "b"), tag_id(&conn, "c"));

        add_tag_relation(&conn, a, b).expect("a->b");
        add_tag_relation(&conn, b, c).expect("b->c");

        // a 的后代闭包 = {a,b,c}
        let mut exp = expand_with_descendants(&conn, &[a]).unwrap();
        exp.sort();
        let mut want = vec![a, b, c];
        want.sort();
        assert_eq!(exp, want);

        // 环检测：c->a 会成环（a 已是 c 的祖先），自环也拒绝
        assert!(add_tag_relation(&conn, c, a).is_err(), "应拒绝成环关系");
        assert!(add_tag_relation(&conn, a, a).is_err(), "应拒绝自环");

        // 多继承：a->c 直接边（c 同时是 b 与 a 的子），仍无环
        add_tag_relation(&conn, a, c).expect("a->c multi-parent");

        // 删除 a->b 后，b 不再是 a 的后代
        remove_tag_relation(&conn, a, b).unwrap();
        let mut exp2 = expand_with_descendants(&conn, &[a]).unwrap();
        exp2.sort();
        let mut want2 = vec![a, c];
        want2.sort();
        assert_eq!(exp2, want2);
    }

    #[test]
    fn relation_and_set_tags_validate_existence_with_friendly_errors() {
        let conn = setup_conn();
        conn.execute(
            "INSERT INTO items (name, path, type) VALUES ('i', 'D:\\i.exe', 'exe')",
            [],
        )
        .unwrap();
        let item_id = conn.last_insert_rowid();
        conn.execute("INSERT INTO tags (name,color) VALUES ('a','#fff')", [])
            .unwrap();
        let a = tag_id(&conn, "a");

        // 不存在的标签/对象 id → 友好文案而非裸 FK 错误
        let err = add_tag_relation(&conn, a, 999_999).expect_err("missing child tag");
        assert!(err.contains("不存在"), "应提示标签不存在: {}", err);
        assert!(!err.contains("FOREIGN KEY"), "不应暴露裸约束错误: {}", err);

        let err = set_item_tags(&conn, item_id, &[a, 999_999]).expect_err("missing tag");
        assert!(err.contains("不存在"), "应提示标签不存在: {}", err);

        let err = set_item_tags(&conn, 999_999, &[a]).expect_err("missing item");
        assert!(err.contains("不存在"), "应提示对象不存在: {}", err);

        // 校验失败不写半份：先设上合法标签，再触发失败，原标签应原样保留
        set_item_tags(&conn, item_id, &[a]).expect("set legal tags");
        let _ = set_item_tags(&conn, item_id, &[999_999]).expect_err("missing tag again");
        assert_eq!(get_item_tags(&conn, item_id).unwrap().len(), 1, "失败不应清掉既有标签");
    }

    #[test]
    fn deleting_tag_cascades_relations() {
        let conn = setup_conn();
        for n in ["p", "ch"] {
            conn.execute("INSERT INTO tags (name,color) VALUES (?1,'#fff')", params![n]).unwrap();
        }
        let (p, ch) = (tag_id(&conn, "p"), tag_id(&conn, "ch"));
        add_tag_relation(&conn, p, ch).unwrap();
        assert_eq!(get_tag_relations(&conn).unwrap().len(), 1);

        remove_tag(&conn, p).unwrap();
        assert!(
            get_tag_relations(&conn).unwrap().is_empty(),
            "删除标签应级联删除其关系边"
        );
    }
}
