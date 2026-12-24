//! 裏で並行して走る一覧取得の結果を、依頼した順に正しく画面へ反映するための仕組み
//!
//! 完了順は依頼順と入れ替わることがあるため、通し番号で新旧を判定する。
//! また、同じフォルダを複数のレーンで開いている時は、どのレーンの依頼でも全レーンへ反映する。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::lane::{Section, Tab};
use crate::types::DirEntry;

/// フォルダごとに、反映済みの結果の通し番号を覚える
#[derive(Default)]
pub(super) struct ListingOrder {
    listings: HashMap<PathBuf, u64>,
    lnk_targets: HashMap<PathBuf, u64>,
}

impl ListingOrder {
    /// 反映済みのものより古い一覧なら false（捨てる）。そうでなければ記録して true
    pub fn accept_listing(&mut self, dir: &Path, seq: u64) -> bool {
        accept(&mut self.listings, dir, seq)
    }

    /// `.lnk` の解決結果について、`accept_listing` と同じ判定をする
    pub fn accept_lnk_targets(&mut self, dir: &Path, seq: u64) -> bool {
        accept(&mut self.lnk_targets, dir, seq)
    }

    /// `seq` より前に依頼した取得の結果を、これから届く分も含めて無効にする
    pub fn supersede(&mut self, dir: &Path, seq: u64) {
        accept(&mut self.listings, dir, seq);
        accept(&mut self.lnk_targets, dir, seq);
    }

    /// 記録が増えすぎたら、開いていないフォルダの分を忘れる
    pub fn prune(&mut self, tabs: &[Tab]) {
        const MAX_REMEMBERED: usize = 512;
        if self.listings.len().max(self.lnk_targets.len()) <= MAX_REMEMBERED {
            return;
        }
        let open: HashSet<PathBuf> = super::open_sections(tabs)
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        self.listings.retain(|p, _| open.contains(p));
        self.lnk_targets.retain(|p, _| open.contains(p));
    }
}

fn accept(applied: &mut HashMap<PathBuf, u64>, dir: &Path, seq: u64) -> bool {
    if applied.get(dir).is_some_and(|&newest| newest > seq) {
        return false;
    }
    applied.insert(dir.to_path_buf(), seq);
    true
}

/// `dir` を表示している一覧を、全タブ・全レーンから集める
pub(super) fn sections_showing<'a>(
    tabs: &'a mut [Tab],
    dir: &'a Path,
) -> impl Iterator<Item = &'a mut Section> {
    tabs.iter_mut()
        .flat_map(|t| &mut t.lanes)
        .flat_map(|l| &mut l.columns)
        .flat_map(|c| &mut c.sections)
        .filter(move |s| s.path == dir)
}

/// `dir` の一覧が届いた時に、選択待ちの項目があれば `(タブ, レーン, 項目)` を取り出す。
///
/// 一覧は他のレーンの依頼でも反映されるため、項目が載っていれば依頼元を問わず選択する
/// （待っているレーン自身の結果は、古いものとして捨てられて届かないことがある）。
/// レーンが閉じられたか別の場所へ移っていたら、選択待ちを取りやめる。
pub(super) fn take_reveal(
    pending: &mut Option<(usize, PathBuf)>,
    tabs: &[Tab],
    requester: usize,
    dir: &Path,
    entries: &[DirEntry],
) -> Option<(usize, usize, PathBuf)> {
    let (lane_id, target) = pending.take_if(|(id, p)| {
        p.parent() == Some(dir) && (*id == requester || entries.iter().any(|e| &e.path == p))
    })?;
    tabs.iter().enumerate().find_map(|(t, tab)| {
        let l = tab.lanes.iter().position(|l| l.id == lane_id)?;
        let root = tab.lanes[l].columns.first()?;
        root.sections
            .iter()
            .any(|s| s.path == dir)
            .then(|| (t, l, target.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = r"\\nas\share\docs";

    fn entry(name: &str) -> DirEntry {
        DirEntry {
            name: name.to_string(),
            path: Path::new(DIR).join(name),
            is_dir: false,
            size: 0,
            modified: String::new(),
            modified_ts: 0,
            resolved_dir_target: None,
        }
    }

    /// 同じフォルダを開いた 2 つのタブ（レーン ID は 1 と 2）
    fn two_tabs() -> Vec<Tab> {
        let mut next_id = 1;
        (0..2)
            .map(|_| Tab::new("t".into(), PathBuf::from(DIR), &mut next_id))
            .collect()
    }

    #[test]
    fn older_results_are_rejected_per_folder() {
        let mut order = ListingOrder::default();
        let dir = Path::new(DIR);
        assert!(order.accept_listing(dir, 5));
        assert!(!order.accept_listing(dir, 4));
        assert!(order.accept_listing(dir, 6));
        assert!(order.accept_listing(Path::new(r"C:\other"), 1));
        // ショートカットの解決は一覧より遅れて届くため、別に数える
        assert!(order.accept_lnk_targets(dir, 5));
        assert!(!order.accept_lnk_targets(dir, 4));
    }

    #[test]
    fn superseded_requests_are_rejected_but_later_ones_are_not() {
        let mut order = ListingOrder::default();
        let dir = Path::new(DIR);
        order.supersede(dir, 10);
        assert!(!order.accept_listing(dir, 9));
        assert!(!order.accept_lnk_targets(dir, 9));
        assert!(order.accept_listing(dir, 11));
        assert!(order.accept_lnk_targets(dir, 11));
    }

    #[test]
    fn every_lane_showing_the_folder_is_visited() {
        let mut tabs = two_tabs();
        for sec in sections_showing(&mut tabs, Path::new(DIR)) {
            sec.set_load_error("切断".into());
        }
        assert!(tabs.iter().all(|t| {
            let sec = &t.lanes[0].columns[0].sections[0];
            !sec.is_loading && sec.load_error.is_some()
        }));
        assert_eq!(
            sections_showing(&mut tabs, Path::new(r"C:\other")).count(),
            0
        );
    }

    #[test]
    fn reveal_accepts_a_listing_requested_by_another_lane() {
        let tabs = two_tabs();
        let (own, other) = (tabs[1].lanes[0].id, tabs[0].lanes[0].id);
        let target = Path::new(DIR).join("a.txt");
        let dir = Path::new(DIR);

        // 目的の項目がまだ載っていない他レーンの結果では、待ち続ける
        let mut pending = Some((own, target.clone()));
        assert!(take_reveal(&mut pending, &tabs, other, dir, &[entry("b.txt")]).is_none());
        assert!(pending.is_some());

        let got = take_reveal(&mut pending, &tabs, other, dir, &[entry("a.txt")]);
        assert_eq!(got, Some((1, 0, target)));
        assert!(pending.is_none());
    }

    #[test]
    fn reveal_is_dropped_when_the_lane_moved_elsewhere() {
        let mut tabs = two_tabs();
        let own = tabs[1].lanes[0].id;
        tabs[1].lanes[0].navigate_to(PathBuf::from(r"C:\other"));
        let mut pending = Some((own, Path::new(DIR).join("a.txt")));
        let got = take_reveal(&mut pending, &tabs, own, Path::new(DIR), &[entry("a.txt")]);
        assert!(got.is_none());
        assert!(pending.is_none());
    }
}
