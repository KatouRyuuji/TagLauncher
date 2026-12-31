//! 集成测试：对象身份链路（真实临时文件）。
//! 覆盖真实文件 add 去重与身份捕获、改名后按身份重定位、惰性对账标记/清除失效、
//! 失效对象按签名找回的快照、锁外计划和受守卫保护的回写，以及文件系统创建/修改时间的写入与对账。

mod common;

use tag_launcher_lib::services::{file_identity, item_service};

/// 真实文件加入后：若所在卷支持文件ID，则捕获身份（volume_serial 落库）；重复加入去重。
#[test]
fn add_real_file_captures_identity_and_dedups() {
    let t = common::temp_db();
    let path = common::write_file(&t.dir, "ident.exe", b"hello");
    let conn = t.db.get_conn();

    let a = item_service::add_item(&conn, &path).expect("add 1");
    let b = item_service::add_item(&conn, &path).expect("add 2");
    assert_eq!(a.id, b.id, "同一真实文件应去重");

    // 若临时卷支持文件ID（NTFS），落库行应带上 volume_serial。
    if file_identity::get_identity(&path).is_some() {
        let vol: Option<i64> = conn
            .query_row("SELECT volume_serial FROM items WHERE id=?1", [a.id], |r| r.get(0))
            .unwrap();
        assert!(vol.is_some(), "NTFS 上应捕获并持久化卷序列号");
    } else {
        eprintln!("skip identity assertion: 临时目录文件系统不支持文件ID");
    }
}

/// 同一文件在磁盘上改名后，用新路径再次 add 应按文件身份归并到原记录（不产生重复行）。
#[test]
fn add_after_rename_dedups_by_identity() {
    let t = common::temp_db();
    let orig = common::write_file(&t.dir, "before.exe", b"payload");
    if file_identity::get_identity(&orig).is_none() {
        eprintln!("skip: 临时目录文件系统不支持文件ID");
        return;
    }
    let conn = t.db.get_conn();
    let a = item_service::add_item(&conn, &orig).expect("add original");
    item_service::set_item_note(&conn, a.id, "改名前的备注").expect("set note");

    // 磁盘上改名，再用新路径加入。
    let renamed = t.dir.join("after.exe");
    std::fs::rename(&orig, &renamed).expect("rename on disk");
    let renamed_str = renamed.to_string_lossy().to_string();
    let b = item_service::add_item(&conn, &renamed_str).expect("add renamed");

    assert_eq!(a.id, b.id, "改名后同一文件应按身份归并");
    let cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cnt, 1, "不应产生重复记录");
    // 记录已更新到最新路径与名称。
    let (name, is_missing): (String, i64) = conn
        .query_row("SELECT name, is_missing FROM items WHERE id=?1", [a.id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(name, "after.exe");
    assert_eq!(is_missing, 0);
    assert_eq!(b.note.as_deref(), Some("改名前的备注"), "按身份归并后备注保留");
}

/// 去重盲区回归：先入了一条无身份记录（身份列 NULL，模拟当时取不到身份入库），
/// 再拖入同路径且本次身份可取时，不得重复 INSERT——应归并到原记录并顺手回填身份与签名。
#[test]
fn add_with_identity_merges_null_identity_record_by_path() {
    let t = common::temp_db();
    let path = common::write_file(&t.dir, "backfill.exe", b"payload-backfill");
    if file_identity::get_identity(&path).is_none() {
        eprintln!("skip: 临时目录文件系统不支持文件ID");
        return;
    }
    let conn = t.db.get_conn();

    // 模拟历史记录：同路径、身份列为 NULL、已标记失效（验证合并时一并清除失效）。
    conn.execute(
        "INSERT INTO items (name, path, type, is_missing) VALUES ('backfill.exe', ?1, 'exe', 1)",
        [&path],
    )
    .unwrap();
    let old_id = conn.last_insert_rowid();

    let item = item_service::add_item(&conn, &path).expect("add with identity");
    assert_eq!(item.id, old_id, "应归并到既有无身份记录而非新建");

    let (cnt, vol, fid, missing, sig): (i64, Option<i64>, Option<String>, i64, Option<i64>) = conn
        .query_row(
            "SELECT COUNT(*), \
             (SELECT volume_serial FROM items WHERE id=?1), \
             (SELECT file_id FROM items WHERE id=?1), \
             (SELECT is_missing FROM items WHERE id=?1), \
             (SELECT sig_size FROM items WHERE id=?1)",
            [old_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(cnt, 1, "同路径不得产生重复行");
    assert!(vol.is_some() && fid.is_some(), "身份应被回填");
    assert_eq!(missing, 0, "合并后应清除失效标记");
    assert!(sig.is_some(), "内容签名应一并回填");

    // 再次拖入仍去重（身份查询此时应命中）。
    let again = item_service::add_item(&conn, &path).expect("add again");
    assert_eq!(again.id, old_id);
    let cnt2: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cnt2, 1);
}

/// 惰性对账：文件在原路径→保持有效并回填签名；文件被删且无法重定位→标记失效。
#[test]
fn reconcile_clears_then_marks_missing_on_real_file() {
    let t = common::temp_db();
    let path = common::write_file(&t.dir, "watched.exe", b"content-here");
    let conn = t.db.get_conn();
    let item = item_service::add_item(&conn, &path).expect("add");

    // 文件仍在 → 对账后不失效。
    item_service::reconcile_items(&conn).expect("reconcile 1");
    let missing1: i64 = conn
        .query_row("SELECT is_missing FROM items WHERE id=?1", [item.id], |r| r.get(0))
        .unwrap();
    assert_eq!(missing1, 0, "文件存在时不应失效");

    // 删除磁盘文件后再对账 → 无法定位 → 标记失效。
    std::fs::remove_file(&path).expect("delete file");
    item_service::reconcile_items(&conn).expect("reconcile 2");
    let missing2: i64 = conn
        .query_row("SELECT is_missing FROM items WHERE id=?1", [item.id], |r| r.get(0))
        .unwrap();
    assert_eq!(missing2, 1, "文件删除且无法重定位时应标记失效");
}

/// 按签名找回的持久化原语：读取"失效且有签名"的对象，回写命中的新路径并清除失效标记、刷新身份。
#[test]
fn signature_relocation_read_and_apply_roundtrip() {
    let t = common::temp_db();
    let conn = t.db.get_conn();

    // 造一个真实目标文件，取其签名，构造一条"失效且带该签名"的记录。
    let target = common::write_file(&t.dir, "recovered.bin", &vec![7u8; 20_000]);
    let sig = file_identity::compute_signature(&target).expect("signature of real file");
    conn.execute(
        "INSERT INTO items (name, path, type, is_missing, sig_size, sig_head, sig_tail) \
         VALUES ('recovered.bin', 'D:\\old\\recovered.bin', 'exe', 1, ?1, ?2, ?3)",
        rusqlite::params![sig.size as i64, sig.head_hash as i64, sig.tail_hash as i64],
    )
    .unwrap();
    let id = conn.last_insert_rowid();
    item_service::set_item_note(&conn, id, "跨盘前的备注").expect("set note");

    // 只读出"失效且有签名"的对象。
    let rows = item_service::read_missing_signatures(&conn).expect("read missing sigs");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].size, sig.size);

    // 回写命中的新路径：更新位置、清除失效、刷新签名/身份。
    let writes = item_service::plan_signature_relocations(&rows, &[(id, target.clone())]);
    let applied = item_service::apply_signature_relocations(&conn, &writes)
        .expect("apply relocations");
    assert_eq!(applied, 1, "应成功回写 1 条");

    let (new_path, missing, new_sig): (String, i64, Option<i64>) = conn
        .query_row(
            "SELECT path, is_missing, sig_size FROM items WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(new_path, target, "路径应更新为找回的真实路径");
    assert_eq!(missing, 0, "找回后应清除失效标记");
    assert_eq!(new_sig, Some(sig.size as i64), "签名应刷新");
    assert_eq!(
        item_service::get_item(&conn, id).unwrap().item.note.as_deref(),
        Some("跨盘前的备注"),
        "找回后备注保留"
    );
    assert_eq!(item_service::apply_signature_relocations(&conn, &writes).unwrap(), 0, "计划重复执行保持幂等");
}

#[test]
fn stale_signature_plan_preserves_newer_database_state() {
    let t = common::temp_db();
    let target = common::write_file(&t.dir, "candidate.bin", b"content signature");
    let sig = file_identity::compute_signature(&target).unwrap();
    let conn = t.db.get_conn();
    for id in 1..=4 {
        conn.execute("INSERT INTO items(id,name,path,type,is_missing,sig_size,sig_head,sig_tail) VALUES (?1,'missing',?2,'exe',1,?3,?4,?5)",
            rusqlite::params![id, format!("D:/old-{id}.bin"), sig.size as i64, sig.head_hash as i64, sig.tail_hash as i64]).unwrap();
    }
    let rows = item_service::read_missing_signatures(&conn).unwrap();
    let found = (1..=4).map(|id| (id, target.clone())).collect::<Vec<_>>();
    let plans = item_service::plan_signature_relocations(&rows, &found);
    assert_eq!(plans.len(), 4);
    conn.execute("UPDATE items SET path='D:/new-path.bin' WHERE id=1", []).unwrap();
    conn.execute("UPDATE items SET is_missing=0 WHERE id=2", []).unwrap();
    conn.execute("UPDATE items SET sig_head=0 WHERE id=3", []).unwrap();
    conn.execute("DELETE FROM items WHERE id=4", []).unwrap();
    assert_eq!(item_service::apply_signature_relocations(&conn, &plans).unwrap(), 0);
    assert_eq!(item_service::get_item(&conn, 1).unwrap().item.path, "D:/new-path.bin");
    assert!(!item_service::get_item(&conn, 2).unwrap().item.is_missing);
    assert_eq!(item_service::get_item(&conn, 3).unwrap().item.path, "D:/old-3.bin");
}

#[test]
fn signature_plan_rejects_changed_and_deleted_candidates() {
    let t = common::temp_db();
    let target = common::write_file(&t.dir, "candidate.bin", b"original");
    let sig = file_identity::compute_signature(&target).unwrap();
    let rows = [item_service::MissingSignatureRow { id: 1, path: "D:/old.bin".into(), size: sig.size, head: sig.head_hash, tail: sig.tail_hash }];
    let found = [(1, target.clone())];
    assert_eq!(item_service::plan_signature_relocations(&rows, &found).len(), 1);
    std::fs::write(&target, b"modified").unwrap();
    assert!(item_service::plan_signature_relocations(&rows, &found).is_empty());
    std::fs::remove_file(&target).unwrap();
    assert!(item_service::plan_signature_relocations(&rows, &found).is_empty());
}

fn disk_times(path: &str) -> (Option<i64>, Option<i64>) {
    let secs = |t: std::io::Result<std::time::SystemTime>| {
        t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64)
    };
    let meta = std::fs::metadata(path).unwrap();
    (secs(meta.created()), secs(meta.modified()))
}

fn db_times(conn: &rusqlite::Connection, id: i64) -> (Option<i64>, Option<i64>) {
    let item = item_service::get_item(conn, id).unwrap().item;
    (item.fs_created_at, item.fs_modified_at)
}

fn set_mtime(path: &str, unix_secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix_secs)).unwrap();
}

/// 导入写入文件时间；对账回填空值、纠正变化，时间不变时不产生写入。
#[test]
fn fs_times_written_on_add_and_reconciled() {
    let t = common::temp_db();
    let path = common::write_file(&t.dir, "timed.exe", b"payload");
    let conn = t.db.get_conn();
    let item = item_service::add_item(&conn, &path).expect("add");
    assert!(item.fs_modified_at.is_some(), "导入时写入修改时间");
    assert_eq!(db_times(&conn, item.id), disk_times(&path));

    // 升级后的旧对象：两列为空 → 对账回填。
    conn.execute("UPDATE items SET fs_created_at = NULL, fs_modified_at = NULL", []).unwrap();
    item_service::reconcile_items(&conn).expect("backfill");
    assert_eq!(db_times(&conn, item.id), disk_times(&path));

    // 修改时间变化 → 对账纠正。
    set_mtime(&path, 1_600_000_000);
    item_service::reconcile_items(&conn).expect("correct");
    assert_eq!(db_times(&conn, item.id).1, Some(1_600_000_000));

    // 时间一致 → 计划为空（不触发多余写入与刷新）。
    let writes = item_service::plan_reconcile(item_service::read_reconcile_snapshot(&conn).unwrap());
    assert!(writes.is_empty(), "时间未变时不应产生写入");
}

/// 计划生成后对象路径被改：文件时间写入受守卫保护而落空。
#[test]
fn fs_times_write_skipped_when_path_changed_after_plan() {
    let t = common::temp_db();
    let path = common::write_file(&t.dir, "guarded.exe", b"payload");
    let conn = t.db.get_conn();
    let item = item_service::add_item(&conn, &path).expect("add");
    conn.execute("UPDATE items SET fs_created_at = NULL, fs_modified_at = NULL", []).unwrap();

    let writes = item_service::plan_reconcile(item_service::read_reconcile_snapshot(&conn).unwrap());
    conn.execute("UPDATE items SET path = 'D:/moved-by-user.exe' WHERE id = ?1", [item.id]).unwrap();
    item_service::apply_reconcile(&conn, &writes).unwrap();
    assert_eq!(db_times(&conn, item.id), (None, None), "过期计划不得覆盖");
}

/// 按文件ID重定位时，文件时间随新路径一并更新。
#[test]
fn relocate_updates_fs_times_from_new_path() {
    let t = common::temp_db();
    let orig = common::write_file(&t.dir, "old-name.exe", b"payload");
    if file_identity::get_identity(&orig).is_none() {
        eprintln!("skip: 临时目录文件系统不支持文件ID");
        return;
    }
    let conn = t.db.get_conn();
    let item = item_service::add_item(&conn, &orig).expect("add");
    let renamed = t.dir.join("new-name.exe").to_string_lossy().to_string();
    std::fs::rename(&orig, &renamed).expect("rename on disk");
    set_mtime(&renamed, 1_500_000_000);

    item_service::reconcile_items(&conn).expect("reconcile");
    let after = item_service::get_item(&conn, item.id).unwrap().item;
    // 按文件ID解析出的是长路径形式，临时目录可能是 8.3 短路径，按文件名比较。
    assert!(after.path.to_lowercase().ends_with("new-name.exe"), "按文件ID重定位到新路径");
    assert_eq!(after.fs_modified_at, Some(1_500_000_000));
    assert_eq!((after.fs_created_at, after.fs_modified_at), disk_times(&renamed));
}

/// 回归 #78：应用原地更新（删旧建新 / 原子替换）导致 NTFS file_id 变化但路径不变。
/// 启动解析、后台对账、批量复制与重新拖入均应自动自愈新 file_id，不报「对象已丢失」也不造重复行。
#[test]
fn in_place_app_update_heals_identity_across_launch_reconcile_copy_and_readd() {
    let t = common::temp_db();
    let exe_path = common::write_file(&t.dir, "MyApp.exe", b"version-1-binary-payload");
    let Some(id_v1) = file_identity::get_identity(&exe_path) else {
        eprintln!("skip: 临时目录文件系统不支持文件ID");
        return;
    };
    let conn = t.db.get_conn();
    let item = item_service::add_item(&conn, &exe_path).expect("add v1");
    item_service::set_item_note(&conn, item.id, "常用启动器").expect("note");

    // 模拟更新器原子替换：写临时文件再删除旧文件后改名覆盖，强制产生新 file_id
    let replace_in_place = |payload: &[u8]| {
        let tmp = t.dir.join("MyApp.exe.new");
        std::fs::write(&tmp, payload).unwrap();
        std::fs::remove_file(&exe_path).unwrap();
        std::fs::rename(&tmp, &exe_path).unwrap();
    };

    // ① 启动前被更新：resolve_current_path 应命中原路径并自愈 file_id
    replace_in_place(b"version-2-binary-payload-updated");
    let id_v2 = file_identity::get_identity(&exe_path).unwrap();
    // 即使某些文件系统恰巧复用 file_id，也手动写一个不同的旧 file_id 保证必走自愈分支
    if id_v2 == id_v1 {
        conn.execute("UPDATE items SET file_id = 'ffffffffffffffff' WHERE id = ?1", [item.id]).unwrap();
    }
    let resolved = item_service::resolve_current_path(&conn, item.id).expect("更新后启动定位应自愈成功");
    assert_eq!(resolved.to_lowercase(), exe_path.to_lowercase());
    let stored_fid_v2: String = conn
        .query_row("SELECT file_id FROM items WHERE id = ?1", [item.id], |r| r.get(0))
        .unwrap();
    assert_eq!(stored_fid_v2, id_v2.file_id_hex(), "启动自愈后库内 file_id 应更新到 v2");

    // ② 对账发现原地更新：reconcile 应自动愈合 file_id 与内容签名
    replace_in_place(b"version-3-longer-binary-payload-for-reconcile");
    let id_v3 = file_identity::get_identity(&exe_path).unwrap();
    if id_v3 == id_v2 {
        conn.execute("UPDATE items SET file_id = 'eeeeeeeeeeeeeeee' WHERE id = ?1", [item.id]).unwrap();
    }
    item_service::reconcile_items(&conn).expect("reconcile heal");
    let (stored_fid_v3, sig_size_v3, missing_v3): (String, Option<i64>, i64) = conn
        .query_row(
            "SELECT file_id, sig_size, is_missing FROM items WHERE id = ?1",
            [item.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(stored_fid_v3, id_v3.file_id_hex(), "对账应自愈到 v3 file_id");
    assert_eq!(sig_size_v3, Some(b"version-3-longer-binary-payload-for-reconcile".len() as i64));
    assert_eq!(missing_v3, 0);

    // ③ 再次拖入原地更新后的同路径文件：应归并并自愈原记录，不产生重复行
    replace_in_place(b"version-4-readd-payload");
    let id_v4 = file_identity::get_identity(&exe_path).unwrap();
    if id_v4 == id_v3 {
        conn.execute("UPDATE items SET file_id = 'dddddddddddddddd' WHERE id = ?1", [item.id]).unwrap();
    }
    let readded = item_service::add_item(&conn, &exe_path).expect("readd v4");
    assert_eq!(readded.id, item.id, "原地更新后重拖应合并到原记录而非新建重复项");
    assert_eq!(readded.note.as_deref(), Some("常用启动器"), "原备注应保留");
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(total, 1);

    // ④ 批量复制路径解析：原地更新后也应成功返回并自愈
    drop(conn);
    replace_in_place(b"version-5-copy-payload");
    let id_v5 = file_identity::get_identity(&exe_path).unwrap();
    {
        let conn = t.db.get_conn();
        if id_v5 == id_v4 {
            conn.execute("UPDATE items SET file_id = 'cccccccccccccccc' WHERE id = ?1", [item.id]).unwrap();
        }
    }
    let (paths, missing_cnt) = item_service::resolve_existing_paths_batch(&t.db, &[item.id]).expect("batch resolve");
    assert_eq!(missing_cnt, 0);
    assert_eq!(paths.len(), 1);
    let conn = t.db.get_conn();
    let stored_fid_v5: String = conn
        .query_row("SELECT file_id FROM items WHERE id = ?1", [item.id], |r| r.get(0))
        .unwrap();
    assert_eq!(stored_fid_v5, id_v5.file_id_hex(), "复制解析后 file_id 应自愈到 v5");
}

/// 回归 #78（回滚型更新器 / Scoop current）：更新器保留旧版 `.old` 在磁盘上并放入新版同路径文件时，
/// 路径优先 + 身份自愈必须继续打开原路径的新版，绝不把启动项劫持到 `.old`。
#[test]
fn rollback_updater_stays_on_fixed_path_and_heals_instead_of_chasing_old_backup() {
    let t = common::temp_db();
    let exe_path = common::write_file(&t.dir, "Tool.exe", b"old-v1-bytes");
    if file_identity::get_identity(&exe_path).is_none() {
        eprintln!("skip: 临时目录文件系统不支持文件ID");
        return;
    }
    let conn = t.db.get_conn();
    let item = item_service::add_item(&conn, &exe_path).expect("add");

    // 模拟更新器：把旧 Tool.exe 改名为 Tool.exe.old（保留在盘上），在原路径写入新 Tool.exe
    let old_backup = t.dir.join("Tool.exe.old");
    std::fs::rename(&exe_path, &old_backup).expect("backup old exe");
    std::fs::write(&exe_path, b"new-v2-bytes-longer").expect("write new exe");
    let new_id = file_identity::get_identity(&exe_path).unwrap();

    let resolved = item_service::resolve_current_path(&conn, item.id).expect("resolve new exe");
    assert!(resolved.to_lowercase().ends_with("tool.exe"), "不得被劫持到 Tool.exe.old：{resolved}");
    let stored_fid: String = conn
        .query_row("SELECT file_id FROM items WHERE id = ?1", [item.id], |r| r.get(0))
        .unwrap();
    assert_eq!(stored_fid, new_id.file_id_hex(), "应自愈为新版 Tool.exe 的 file_id");
}

/// 两个均已入库的对象在外部互换文件名时，不得把对方的 file_id 抢占过来，而应按各自原 file_id 定位。
#[test]
fn external_swap_of_two_tracked_items_does_not_steal_other_identity() {
    let t = common::temp_db();
    let a_path = common::write_file(&t.dir, "a.exe", b"payload-a");
    let b_path = common::write_file(&t.dir, "b.exe", b"payload-b-longer");
    let (Some(id_a), Some(id_b)) = (file_identity::get_identity(&a_path), file_identity::get_identity(&b_path)) else {
        eprintln!("skip: 临时目录文件系统不支持文件ID");
        return;
    };
    let conn = t.db.get_conn();
    let item_a = item_service::add_item(&conn, &a_path).expect("add a");
    let item_b = item_service::add_item(&conn, &b_path).expect("add b");

    // 外部互换 a.exe 与 b.exe
    let tmp = t.dir.join("swap.tmp");
    std::fs::rename(&a_path, &tmp).unwrap();
    std::fs::rename(&b_path, &a_path).unwrap();
    std::fs::rename(&tmp, &b_path).unwrap();

    let resolved_a = item_service::resolve_current_path(&conn, item_a.id).expect("resolve a after swap");
    assert!(resolved_a.to_lowercase().ends_with("b.exe"), "a 的原路径已被 b 占用，应按原 ID 追到 b.exe：{resolved_a}");
    let resolved_b = item_service::resolve_current_path(&conn, item_b.id).expect("resolve b after swap");
    assert!(resolved_b.to_lowercase().ends_with("a.exe"), "b 应按原 ID 追到 a.exe：{resolved_b}");

    // 各自身份保持不变
    let fid_a: String = conn.query_row("SELECT file_id FROM items WHERE id = ?1", [item_a.id], |r| r.get(0)).unwrap();
    let fid_b: String = conn.query_row("SELECT file_id FROM items WHERE id = ?1", [item_b.id], |r| r.get(0)).unwrap();
    assert_eq!(fid_a, id_a.file_id_hex());
    assert_eq!(fid_b, id_b.file_id_hex());
}

/// 手动重新绑定：保留原对象全部元数据；若目标文件已在库中存在重复项，自动合并元数据并删除重复项。
#[test]
fn rebind_item_preserves_metadata_and_merges_duplicate_row() {
    use tag_launcher_lib::services::{cabinet_service, tag_service};

    let t = common::temp_db();
    let old_path = common::write_file(&t.dir, "app_v1.exe", b"v1-exe");
    let new_path = common::write_file(&t.dir, "app_v2.exe", b"v2-exe-new-version");
    let conn = t.db.get_conn();

    let old_item = item_service::add_item(&conn, &old_path).expect("add old");
    let dup_item = item_service::add_item(&conn, &new_path).expect("add dup");

    let tag_a = tag_service::add_tag(&conn, "工具", "#3b82f6").unwrap();
    let tag_b = tag_service::add_tag(&conn, "开发", "#10b981").unwrap();
    tag_service::set_item_tags(&conn, old_item.id, &[tag_a.id]).unwrap();
    tag_service::set_item_tags(&conn, dup_item.id, &[tag_b.id]).unwrap();

    let cab_1 = cabinet_service::add_cabinet(&conn, "常用", "#6366f1").unwrap();
    let cab_2 = cabinet_service::add_cabinet(&conn, "工作", "#f59e0b").unwrap();
    cabinet_service::add_item_to_cabinet(&conn, cab_1.id, old_item.id).unwrap();
    cabinet_service::add_item_to_cabinet(&conn, cab_2.id, dup_item.id).unwrap();

    item_service::set_item_note(&conn, old_item.id, "旧版备注").unwrap();
    item_service::set_item_note(&conn, dup_item.id, "新版补充").unwrap();
    item_service::set_item_alias(&conn, old_item.id, "我的启动器").unwrap();
    item_service::update_item_icon(&conn, old_item.id, Some("C:\\custom\\icon.png".into())).unwrap();
    item_service::toggle_favorite(&conn, dup_item.id).unwrap();

    // 删除旧文件并标失效
    std::fs::remove_file(&old_path).unwrap();
    item_service::reconcile_items(&conn).unwrap();
    assert!(item_service::get_item(&conn, old_item.id).unwrap().item.is_missing);

    // 重新绑定 old_item 到 new_path（命中已入库的 dup_item）
    let res = item_service::rebind_item(&conn, old_item.id, &new_path).expect("rebind & merge");
    assert_eq!(res.item.item.id, old_item.id);
    assert_eq!(res.merged_count, 1);
    assert_eq!(res.merged_ids, vec![dup_item.id]);
    assert!(!res.item.item.is_missing);
    assert_eq!(res.item.item.name, "app_v2.exe");
    assert!(res.item.item.is_favorite, "合并后应保留任一方的收藏状态");
    assert_eq!(res.item.item.alias.as_deref(), Some("我的启动器"), "原别名应保留");
    assert_eq!(res.item.item.icon_path.as_deref(), Some("C:\\custom\\icon.png"), "自定义图标应保留");
    assert_eq!(res.item.item.note.as_deref(), Some("旧版备注\n新版补充"), "双方不同备注应合并保留");

    let tag_names: Vec<String> = res.item.tags.iter().map(|t| t.name.clone()).collect();
    assert_eq!(tag_names, vec!["工具", "开发"], "标签应并集合并且原标签顺序在前");

    let total: i64 = conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(total, 1, "重复项应已删除");

    let cab_ids: Vec<i64> = {
        let mut s = conn.prepare("SELECT cabinet_id FROM cabinet_items WHERE item_id = ?1 ORDER BY cabinet_id").unwrap();
        s.query_map([old_item.id], |r| r.get(0)).unwrap().filter_map(Result::ok).collect()
    };
    assert_eq!(cab_ids, vec![cab_1.id, cab_2.id], "两个文件柜归属均应保留");
}

/// 重新绑定拒绝跨大类（文件 ↔ 普通文件夹），且冲突身份回填在 apply_reconcile 中按实际受影响行数计 0。
#[test]
fn rebind_rejects_folder_file_mismatch_and_reconcile_counts_actual_writes() {
    let t = common::temp_db();
    let file_path = common::write_file(&t.dir, "one.exe", b"bin");
    let dir_path = t.dir.join("sub_folder");
    std::fs::create_dir_all(&dir_path).unwrap();
    let dir_str = dir_path.to_string_lossy().to_string();

    let conn = t.db.get_conn();
    let f_item = item_service::add_item(&conn, &file_path).unwrap();
    let d_item = item_service::add_item(&conn, &dir_str).unwrap();

    assert!(item_service::rebind_item(&conn, f_item.id, &dir_str).is_err());
    assert!(item_service::rebind_item(&conn, d_item.id, &file_path).is_err());

    // 真实硬链接（两条路径在磁盘上共享同一个 NTFS file_id）场景：
    // ① add_item 不劫持原对象路径，降级为无身份独立行；
    // ② 对账感知该身份已归属 f_item，不再反复触发虚假刷新风暴（二次对账 applied == 0）。
    let hardlink_path = t.dir.join("one_hardlink.exe");
    if std::fs::hard_link(&file_path, &hardlink_path).is_ok() {
        let link_str = hardlink_path.to_string_lossy().to_string();
        let link_item = item_service::add_item(&conn, &link_str).expect("add hardlink");
        assert_ne!(link_item.id, f_item.id, "硬链接不得劫持原记录");
        assert_eq!(
            item_service::get_item(&conn, f_item.id).unwrap().item.path.to_lowercase(),
            file_path.to_lowercase(),
            "原记录路径不得被硬链接改写"
        );
        let link_fid: Option<String> = conn
            .query_row("SELECT file_id FROM items WHERE id = ?1", [link_item.id], |r| r.get(0))
            .unwrap();
        assert!(link_fid.is_none(), "硬链接冲突应降级为无身份独立行");

        // 首遍对账（最多补齐时间戳/签名），第二遍必须彻底收敛为 0 写入（不触发 60s 刷新风暴）
        let snap1 = item_service::read_reconcile_snapshot(&conn).unwrap();
        let writes1 = item_service::plan_reconcile(snap1);
        let _ = item_service::apply_reconcile(&conn, &writes1).unwrap();

        let snap2 = item_service::read_reconcile_snapshot(&conn).unwrap();
        let writes2 = item_service::plan_reconcile(snap2);
        let counts2 = item_service::apply_reconcile(&conn, &writes2).unwrap();
        assert_eq!(counts2.applied, 0, "硬链接/克隆盘冲突无身份行二次对账不得反复触发虚假刷新");

        // 二轮复核 B1：把另一个失效项重新绑定到硬链接路径，不得误删仍在存活的原路径对象 f_item
        let gone_path = common::write_file(&t.dir, "gone_rebind.exe", b"gone");
        let gone_item = item_service::add_item(&conn, &gone_path).unwrap();
        std::fs::remove_file(&gone_path).unwrap();
        item_service::reconcile_items(&conn).unwrap();

        let rebind_res = item_service::rebind_item(&conn, gone_item.id, &link_str).expect("rebind to hardlink");
        assert!(item_service::get_item(&conn, f_item.id).is_ok(), "不得误删不同物理路径上的存活硬链接兄弟项");
        assert_eq!(rebind_res.merged_ids, vec![link_item.id], "仅合并同路径的 link_item，不波及 f_item");
    }
}

/// 二轮复核 B2：重新绑定文件夹时同步关联文件柜、迁移忽略名单，并把原路径已消失的子对象迁往新位置保留原标签。
#[test]
fn rebind_folder_syncs_cabinet_ignored_and_missing_children() {
    use tag_launcher_lib::services::{cabinet_service, tag_service, watch_service};

    let t = common::temp_db();
    let old_dir = t.dir.join("assets_old");
    let new_dir = t.dir.join("assets_new");
    std::fs::create_dir_all(&old_dir).unwrap();
    let old_child = common::write_file(&t.dir, "assets_old/hero.png", b"png-hero");
    let old_dir_s = old_dir.to_string_lossy().to_string();
    let new_dir_s = new_dir.to_string_lossy().to_string();

    let (folder_id, child_id, cab_id) = {
        let conn = t.db.get_conn();
        let folder = item_service::add_item(&conn, &old_dir_s).unwrap();
        let child = item_service::add_item(&conn, &old_child).unwrap();
        let tag = tag_service::add_tag(&conn, "角色原画", "#3b82f6").unwrap();
        tag_service::set_item_tags(&conn, child.id, &[tag.id]).unwrap();
        let cab = cabinet_service::add_cabinet(&conn, "素材库", "#10b981").unwrap();
        cabinet_service::set_cabinet_folder(&conn, cab.id, Some(&old_dir_s)).unwrap();
        let ignored_child = old_dir.join("skip.tmp").to_string_lossy().to_string();
        conn.execute(
            "INSERT INTO ignored_paths (path_key, path) VALUES (?1, ?2)",
            rusqlite::params![ignored_child.replace('/', "\\").to_lowercase(), ignored_child],
        )
        .unwrap();
        (folder.id, child.id, cab.id)
    };

    // 模拟跨盘拷贝后旧目录删除：新目录中存在对应文件（新 file_id）
    std::fs::create_dir_all(&new_dir).unwrap();
    let new_child = common::write_file(&t.dir, "assets_new/hero.png", b"png-hero");
    std::fs::remove_dir_all(&old_dir).unwrap();

    let res = item_service::rebind_item_db(&t.db, folder_id, &new_dir_s).expect("rebind folder");
    assert!(res.watch_affected, "关联柜移动后应标记 watch_affected 触发重载");
    assert_eq!(
        res.old_path.replace('/', "\\").to_lowercase(),
        old_dir_s.replace('/', "\\").to_lowercase(),
        "rebind 应返回旧路径供前端同步浏览态"
    );

    let conn = t.db.get_conn();
    let cabs = cabinet_service::get_cabinets(&conn).unwrap();
    let cab = cabs.into_iter().find(|c| c.id == cab_id).unwrap();
    assert_eq!(
        cab.folder_path.as_deref().map(|s| s.to_lowercase()),
        Some(new_dir_s.to_lowercase()),
        "关联文件柜 folder_path 应同步至新目录"
    );

    let migrated_child = item_service::get_item(&conn, child_id).unwrap();
    assert!(!migrated_child.item.is_missing);
    assert_eq!(
        migrated_child.item.path.replace('/', "\\").to_lowercase(),
        new_child.replace('/', "\\").to_lowercase(),
        "原目录下已消失的子项应迁移到新目录"
    );
    assert_eq!(
        migrated_child.tags.iter().map(|tg| tg.name.as_str()).collect::<Vec<_>>(),
        vec!["角色原画"],
        "子项原有标签应完整保留"
    );

    let ignored = watch_service::list_ignored_paths(&conn, None).unwrap();
    let expected_ignored = new_dir.join("skip.tmp").to_string_lossy().to_string();
    assert_eq!(
        ignored
            .iter()
            .map(|s| s.replace('/', "\\").to_lowercase())
            .collect::<Vec<_>>(),
        vec![expected_ignored.replace('/', "\\").to_lowercase()],
        "原目录下的忽略路径前缀应迁移到新目录"
    );
}

/// 二轮复核 B3：同路径上同时存在失效历史行（小 ID）与存活行（大 ID）时，
/// 原子保存换 file_id 不得让失效行抢占新身份并把存活行打成失效。
#[test]
fn reconcile_live_row_not_hijacked_by_missing_duplicate_on_same_path() {
    let t = common::temp_db();
    let doc_path = common::write_file(&t.dir, "doc.txt", b"v1");
    let conn = t.db.get_conn();
    // 先插入一条同路径的历史失效行（较小 ID）
    conn.execute(
        "INSERT INTO items (name, path, type, is_missing) VALUES ('doc.txt', ?1, 'text', 1)",
        [&doc_path],
    )
    .unwrap();
    let dead_id = conn.last_insert_rowid();
    // 再插入存活行（较大 ID，带真实 file_id）
    let meta = tag_launcher_lib::services::file_identity::get_identity(&doc_path);
    let (vol, fid) = match meta {
        Some(i) => (Some(i.volume_serial as i64), Some(i.file_id_hex())),
        None => (None, None),
    };
    conn.execute(
        "INSERT INTO items (name, path, type, is_missing, volume_serial, file_id) VALUES ('doc.txt', ?1, 'text', 0, ?2, ?3)",
        rusqlite::params![&doc_path, vol, fid],
    )
    .unwrap();
    let live_id = conn.last_insert_rowid();

    // 原子保存替换文件产生新 file_id
    let tmp = common::write_file(&t.dir, "doc.txt.tmp", b"v2-atomic");
    std::fs::remove_file(&doc_path).unwrap();
    std::fs::rename(&tmp, &doc_path).unwrap();

    item_service::reconcile_items(&conn).unwrap();
    assert!(!item_service::get_item(&conn, live_id).unwrap().item.is_missing, "存活行应自愈保持存活");
    assert!(item_service::get_item(&conn, dead_id).unwrap().item.is_missing, "历史失效行不得抢占存活行的新 file_id");
}

/// 三轮复核：
/// 1) 目录内隐藏项（hide_from_all=1）重绑到非监视/非可见父目录下时，自动恢复 hide_from_all=0，避免重绑后从「全部」消失；
/// 2) 文件夹重绑（含 rebind_item 单连接入口）遇到新目录已预导入的无标签重复子项时，自动合并元数据并删掉重复子项，且不误删子目录忽略名单。
#[test]
fn rebind_resets_orphaned_hide_from_all_and_merges_preimported_child_duplicate() {
    use tag_launcher_lib::services::{tag_service, watch_service};

    let t = common::temp_db();
    let watched = t.dir.join("watched");
    let outside = t.dir.join("outside");
    std::fs::create_dir_all(&watched).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let watched_file = common::write_file(&t.dir, "watched/nested.txt", b"n");
    let outside_file = common::write_file(&t.dir, "outside/escaped.txt", b"e");

    {
        let conn = t.db.get_conn();
        let wdir = item_service::add_item(&conn, watched.to_str().unwrap()).unwrap();
        let nested = item_service::add_item(&conn, &watched_file).unwrap();
        watch_service::set_item_watch(&conn, wdir.id, true).unwrap();
        assert!(item_service::get_item(&conn, nested.id).unwrap().item.hide_from_all);

        let moved = item_service::rebind_item(&conn, nested.id, &outside_file).expect("rebind outside");
        assert!(
            !moved.item.item.hide_from_all,
            "重绑到无覆盖根的位置后应恢复在「全部」可见"
        );
    }

    // 文件夹重绑：新目录已有预导入的无标签重复子项与既有子目录忽略项
    let old_dir = t.dir.join("pack_old");
    let new_dir = t.dir.join("pack_new");
    std::fs::create_dir_all(old_dir.join("sub")).unwrap();
    let old_child = common::write_file(&t.dir, "pack_old/sub/keep.txt", b"keep");
    let old_dir_s = old_dir.to_string_lossy().to_string();
    let new_dir_s = new_dir.to_string_lossy().to_string();

    let (folder_id, tagged_child_id, dup_child_id) = {
        let conn = t.db.get_conn();
        let folder = item_service::add_item(&conn, &old_dir_s).unwrap();
        let tagged = item_service::add_item(&conn, &old_child).unwrap();
        let tag = tag_service::add_tag(&conn, "珍藏", "#f59e0b").unwrap();
        tag_service::set_item_tags(&conn, tagged.id, &[tag.id]).unwrap();

        std::fs::create_dir_all(new_dir.join("sub")).unwrap();
        let new_child = common::write_file(&t.dir, "pack_new/sub/keep.txt", b"keep");
        let dup = item_service::add_item(&conn, &new_child).unwrap();
        let pre_ignored = new_dir
            .join("sub")
            .join("already_ignored.log")
            .to_string_lossy()
            .to_string();
        conn.execute(
            "INSERT INTO ignored_paths (path_key, path) VALUES (?1, ?2)",
            rusqlite::params![pre_ignored.replace('/', "\\").to_lowercase(), pre_ignored],
        )
        .unwrap();
        std::fs::remove_dir_all(&old_dir).unwrap();
        (folder.id, tagged.id, dup.id)
    };

    let conn = t.db.get_conn();
    let res = item_service::rebind_item(&conn, folder_id, &new_dir_s).expect("rebind folder via conn");
    assert!(
        res.merged_ids.contains(&dup_child_id),
        "新目录已预导入的重复子项应被合并并删除：{:?}",
        res.merged_ids
    );
    assert!(item_service::get_item(&conn, dup_child_id).is_err(), "重复子项应已删除");
    let kept = item_service::get_item(&conn, tagged_child_id).unwrap();
    assert!(!kept.item.is_missing);
    assert_eq!(kept.tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), vec!["珍藏"]);

    let ignored = watch_service::list_ignored_paths(&conn, None).unwrap();
    assert!(
        ignored.iter().any(|p| p.to_lowercase().ends_with("already_ignored.log")),
        "unignore_exact_path 不得误删目标子目录原有的忽略项：{ignored:?}"
    );
}
