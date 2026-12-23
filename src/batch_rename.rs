//! 複数項目の名前をまとめて変更する（規則から新しい名前を作る → 検証 → 実行）

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::file_ops;

/// 新しい名前の作り方
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameRule {
    Replace {
        find: String,
        replace: String,
        match_case: bool,
        /// 拡張子も置換の対象にする
        include_ext: bool,
    },
    /// `{name}`（元の名前）と `{n}`（連番）を含むひな形。拡張子は元のまま
    Template {
        pattern: String,
        start: u32,
        digits: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameItem {
    pub path: PathBuf,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedRename {
    pub from: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub error: Option<String>,
}

impl PlannedRename {
    pub fn is_changed(&self) -> bool {
        self.old_name != self.new_name
    }
}

/// 拡張子の前後で分ける（フォルダと `.gitignore` のような名前は分けない）
fn split_ext(name: &str, is_dir: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => name.split_at(i),
        _ => (name, ""),
    }
}

fn replace_all(text: &str, find: &str, replace: &str, match_case: bool) -> String {
    if find.is_empty() {
        return text.to_string();
    }
    if match_case {
        return text.replace(find, replace);
    }
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let needle: Vec<char> = find.chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let hit = chars.len() - i >= needle.len()
            && needle.iter().zip(&chars[i..]).all(|(&n, &c)| same(n, c));
        if hit {
            out.push_str(replace);
            i += needle.len();
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn new_name(rule: &RenameRule, name: &str, is_dir: bool, index: usize) -> String {
    let (stem, ext) = split_ext(name, is_dir);
    match rule {
        RenameRule::Replace {
            find,
            replace,
            match_case,
            include_ext,
        } => {
            if *include_ext {
                replace_all(name, find, replace, *match_case)
            } else {
                replace_all(stem, find, replace, *match_case) + ext
            }
        }
        RenameRule::Template {
            pattern,
            start,
            digits,
        } => {
            let number = format!("{:0width$}", *start as usize + index, width = *digits);
            // 元の名前に `{n}` が含まれていても置き換えないよう、連番を先に入れる
            pattern.replace("{n}", &number).replace("{name}", stem) + ext
        }
    }
}

fn compare_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 新しい名前を決め、実行前に分かる問題を調べる。`existing` は同じフォルダにある項目のパス
pub fn plan<'a>(
    items: &[RenameItem],
    rule: &RenameRule,
    existing: impl IntoIterator<Item = &'a Path>,
) -> Vec<PlannedRename> {
    let mut planned: Vec<PlannedRename> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let old_name = item
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let new_name = new_name(rule, &old_name, item.is_dir, i);
            let error = file_ops::invalid_name_reason(&new_name).map(str::to_string);
            PlannedRename {
                from: item.path.clone(),
                old_name,
                new_name,
                error,
            }
        })
        .collect();

    let renamed_away: HashSet<String> = items.iter().map(|i| compare_key(&i.path)).collect();
    let occupied: HashSet<String> = existing
        .into_iter()
        .map(compare_key)
        .filter(|k| !renamed_away.contains(k))
        .collect();
    let target_key = |p: &PlannedRename| compare_key(&p.from.with_file_name(&p.new_name));
    let mut uses: HashMap<String, usize> = HashMap::new();
    for p in planned.iter().filter(|p| p.error.is_none()) {
        *uses.entry(target_key(p)).or_default() += 1;
    }
    for p in planned.iter_mut().filter(|p| p.error.is_none()) {
        let key = target_key(p);
        if uses.get(&key).is_some_and(|&n| n > 1) {
            p.error = Some("変更後の名前が重複しています".to_string());
        } else if occupied.contains(&key) {
            p.error = Some("同名の項目が既に存在します".to_string());
        }
    }
    planned
}

/// `(現在のパス, 新しいパス)` をまとめて変更する。1 件でも失敗したら全件を元の名前へ戻す。
/// `a→b, b→a` のような入れ替えもできるよう、一度すべて一時名にしてから最終名にする。
pub fn apply(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let from_keys: HashSet<String> = pairs.iter().map(|(f, _)| compare_key(f)).collect();
    let mut to_keys = HashSet::new();
    for (from, to) in pairs {
        if !to_keys.insert(compare_key(to)) {
            return Err(format!("変更後の名前が重複しています: {}", to.display()));
        }
        if std::fs::symlink_metadata(from).is_err() {
            return Err(format!("対象が見つかりません: {}", from.display()));
        }
        if !from_keys.contains(&compare_key(to)) && std::fs::symlink_metadata(to).is_ok() {
            return Err(format!("同名の項目が既に存在します: {}", to.display()));
        }
    }

    // 実行済みのリネーム `(元, 先)`。失敗時は逆順に戻す
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut step = |from: &Path, to: &Path, shown: &Path| -> Result<(), String> {
        if let Err(e) = std::fs::rename(from, to) {
            let stuck: Vec<String> = done
                .iter()
                .rev()
                .filter(|(a, b)| std::fs::rename(b, a).is_err())
                .map(|(_, b)| b.display().to_string())
                .collect();
            let note = if stuck.is_empty() {
                "すべて元の名前のままにしました".to_string()
            } else {
                format!("元に戻せなかった項目: {}", stuck.join(", "))
            };
            return Err(format!(
                "名前を変更できませんでした ({}): {}（{}）",
                shown.display(),
                e,
                note
            ));
        }
        done.push((from.to_path_buf(), to.to_path_buf()));
        Ok(())
    };

    let mut temps = Vec::with_capacity(pairs.len());
    for (from, _) in pairs {
        let temp = file_ops::temp_sibling(from);
        step(from, &temp, from)?;
        temps.push(temp);
    }
    for (temp, (from, to)) in temps.iter().zip(pairs) {
        step(temp, to, from)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(names: &[&str]) -> Vec<RenameItem> {
        names
            .iter()
            .map(|n| RenameItem {
                path: Path::new(r"C:\d").join(n),
                is_dir: false,
            })
            .collect()
    }

    fn names(planned: &[PlannedRename]) -> Vec<&str> {
        planned.iter().map(|p| p.new_name.as_str()).collect()
    }

    fn replace(find: &str, to: &str) -> RenameRule {
        RenameRule::Replace {
            find: find.into(),
            replace: to.into(),
            match_case: false,
            include_ext: false,
        }
    }

    #[test]
    fn rules_build_names_and_keep_extensions() {
        let it = items(&["IMG_01.jpg", "img_02.JPG", ".gitignore"]);
        assert_eq!(
            names(&plan(&it, &replace("img", "写真"), [])),
            ["写真_01.jpg", "写真_02.JPG", ".gitignore"]
        );
        let seq = RenameRule::Template {
            pattern: "旅行_{n}_{name}".into(),
            start: 9,
            digits: 3,
        };
        assert_eq!(
            names(&plan(&it[..2], &seq, [])),
            ["旅行_009_IMG_01.jpg", "旅行_010_img_02.JPG"]
        );
    }

    #[test]
    fn plan_flags_duplicates_collisions_and_bad_names() {
        let it = items(&["a1.txt", "a2.txt"]);
        let same = RenameRule::Template {
            pattern: "x".into(),
            start: 1,
            digits: 1,
        };
        assert!(plan(&it, &same, []).iter().all(|p| p.error.is_some()));

        let other = PathBuf::from(r"C:\d\B1.TXT");
        let planned = plan(&it, &replace("a", "b"), [other.as_path()]);
        assert!(planned[0].error.is_some());
        assert!(planned[1].error.is_none());

        assert!(plan(&it, &replace("a", "a:"), [])[0].error.is_some());
        // 対象同士で名前が入れ替わるのは問題ない
        let own = it[1].path.clone();
        assert!(plan(&it[..], &replace("zz", ""), [own.as_path()])
            .iter()
            .all(|p| p.error.is_none()));
    }

    #[test]
    fn apply_swaps_names_and_rolls_back_on_failure() {
        let dir = std::env::temp_dir().join(format!("chainflow_batch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        apply(&[(a.clone(), b.clone()), (b.clone(), a.clone())]).unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "B");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "A");

        // 2 件目の出力先が無効（存在しないフォルダ）なら、1 件目も元に戻る
        let bad = dir.join("missing").join("z");
        assert!(apply(&[(a.clone(), c.clone()), (b.clone(), bad)]).is_err());
        assert!(a.exists() && b.exists() && !c.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
