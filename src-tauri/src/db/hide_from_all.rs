use rusqlite::Connection;

/// 「路径位于根之下」且不含根自身；参数为 [`like_pattern`] 的结果。
/// 与关联柜成员、v025 回填同一口径。
pub const UNDER_FOLDER: &str = "replace(path, '/', '\\') LIKE ?1 ESCAPE '^'";

/// 路径匹配与关联柜成员同一口径：`/` 与 `\` 等价，LIKE 对 ASCII 不区分大小写，
/// 前缀带末尾 `\`，因此 `D:\foo` 不会误中 `D:\foobar`。
pub fn like_pattern(folder: &str) -> String {
    let raw = folder.trim();
    if raw.is_empty() {
        return "%".to_string();
    }
    let unified = raw.replace('/', "\\");
    let trimmed = unified.trim_end_matches('\\');
    let prefix = if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else if trimmed.is_empty() && raw.starts_with('/') && !raw.starts_with("//") {
        "\\".to_string()
    } else if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\\")
    };
    let mut pattern = String::new();
    for ch in prefix.chars() {
        if matches!(ch, '%' | '_' | '^') {
            pattern.push('^');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

/// 把位于 `root` 之下（不含根自身）、仍为 0 的行打成 hide_from_all=1。
/// 空根（会变成匹配全部的 `%`）直接跳过，避免误伤整库。
pub fn backfill_under_folder(conn: &Connection, root: &str) -> Result<usize, rusqlite::Error> {
    let pattern = like_pattern(root);
    if pattern == "%" {
        return Ok(0);
    }
    conn.execute(
        &format!("UPDATE items SET hide_from_all = 1 WHERE hide_from_all = 0 AND replace(path, '/', '\\') != '\\' AND {UNDER_FOLDER}"),
        [pattern],
    )
}

/// 对多个根依次回填；已是 1 的行不改写。
pub fn backfill_under_folders<I, S>(conn: &Connection, roots: I) -> Result<usize, rusqlite::Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut updated = 0usize;
    for root in roots {
        updated += backfill_under_folder(conn, root.as_ref())?;
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_pattern_is_prefix_only_and_escapes() {
        assert_eq!(like_pattern(r"D:\foo"), r"D:\foo\%");
        assert_eq!(like_pattern(r"D:\foo\"), r"D:\foo\%");
        assert_eq!(like_pattern("D:/foo"), r"D:\foo\%");
        assert_eq!(like_pattern("D:"), r"D:\%");
        assert_eq!(like_pattern(""), "%");
        assert_eq!(like_pattern("/"), r"\%");
        assert_eq!(like_pattern("/Users/alice"), r"\Users\alice\%");
        assert_eq!(like_pattern(r"D:\a_b%c^"), r"D:\a^_b^%c^^\%");
    }

    #[test]
    fn empty_root_does_not_hide_the_whole_library() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, path TEXT, hide_from_all INTEGER NOT NULL DEFAULT 0);
             INSERT INTO items (path) VALUES ('D:\\loose.exe');",
        )
        .unwrap();
        assert_eq!(backfill_under_folder(&conn, "  ").unwrap(), 0);
        let flag: i64 = conn
            .query_row("SELECT hide_from_all FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(flag, 0);
    }
}
