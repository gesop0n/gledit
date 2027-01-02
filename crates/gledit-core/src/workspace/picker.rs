//! ファイル名検索、タブ一覧、プロジェクトGrep、位置の候補、診断の一覧、ドキュメント内シンボルの
//! 一覧、ワークスペースシンボルの検索で共通のピッカー（ADR-0010、ADR-0011、ADR-0019、
//! ADR-0024、ADR-0030、ADR-0034、ADR-0045、ADR-0053、ADR-0054）。

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use super::diagnostics_picker::{DiagnosticsStamp, ListedDiagnostic};
use super::{DiskState, LocationPickerKind, Overlay, PaneFocus, Workspace, absolute};
use crate::composition::Composition;
use crate::display::fit_path;
use crate::effect::{LspRequestSlot, RequestId, WorkspaceEffect};
use crate::exclude::SearchExcludes;
use crate::file_io::FileIoError;
use crate::file_walk::FileListing;
use crate::fuzzy::{Candidates, FuzzyMatcher};
use crate::grep::{GREP_HIT_LIMIT, GrepHit, GrepOverlay, GrepResult};
use crate::jump::TargetPosition;
use crate::lsp::{CodeAction, DiagnosticSeverity, LocationTarget};
use crate::regex_engine;
use crate::search::CaseSensitivity;
use crate::vim::{KeyCode, KeyEvent, VimOutcome};
use crate::{ByteOffset, DocumentId, DocumentRevision, ViewId, VirtualText};

/// ファイル名検索の候補にするファイル数の上限。
pub const FILE_LIMIT: usize = 50_000;

/// Grepの行の `相対パス:行番号` に使う表示列数の上限。超える分はパスの前を省略して、一致行が
/// 一覧に収まるようにする。
const HIT_LOCATION_COLUMNS: usize = 40;

/// ピッカーの表示に使う状態。候補の行は [`Workspace::picker_rows`] で取得する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerState {
    /// 変換中の文字列を含む検索欄の表示。
    pub query: String,
    /// `query` のうち、変換中の部分のバイト範囲。
    pub preedit: Option<Range<usize>>,
    /// `query` 内のカーソルのバイト位置。
    pub cursor: usize,
    /// 選択中の行。一致する候補がなければ `None`。
    pub selected: Option<usize>,
    /// 検索語に一致した候補の数。
    pub matched: usize,
    pub total: usize,
    /// ファイルを列挙している。
    pub loading: bool,
    /// 現在の検索語の絞り込み、Grep、ワークスペースシンボルの検索の結果を待っている。候補の行は
    /// 直前の結果のままになる。
    pub filtering: bool,
    /// ファイル数、Grepの一致、位置の候補、診断、シンボルの上限に達して、残りを列挙、検索、
    /// 保持していない。
    pub truncated: bool,
    /// Grepの検索語を正規表現として照合する。
    pub regex: bool,
    /// 検索や列挙の失敗。Grepでは、正規表現の誤りと、照合できずに飛ばした行の説明も含む。
    pub error: Option<String>,
}

/// ピッカーの候補の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerRow {
    pub label: String,
    /// `label` のうち、検索語に一致した文字の位置（`char` 単位）。
    pub highlights: Vec<usize>,
    pub selected: bool,
    pub dirty: bool,
    pub external_conflict: bool,
    pub deleted: bool,
    /// 診断の一覧の行だけが持つ。
    pub diagnostic: Option<PickerDiagnostic>,
    /// ワークスペースシンボルの行だけが持つ、`label` の末尾にある `パス:行番号` の文字（`char`）数。
    pub location_suffix_chars: Option<usize>,
}

/// 診断の一覧の行が、`label`（`パス:行番号  メッセージ`）とは別に持つ情報。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerDiagnostic {
    pub severity: DiagnosticSeverity,
    /// `label` の先頭にある `パス:行番号` の文字（`char`）数。
    pub location_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    File(PathBuf),
    Tab(ViewId),
    Hit(GrepHit),
    Location(LocationTarget),
    Diagnostic(ListedDiagnostic),
    Symbol {
        document: DocumentId,
        at: ByteOffset,
    },
    WorkspaceSymbol {
        target: LocationTarget,
        /// 行の末尾にある `パス:行番号` の文字（`char`）数。
        location_chars: usize,
    },
    CodeAction(Arc<Value>),
}

/// 実行中のファイル列挙。破棄すると走査を打ち切らせる。
#[derive(Debug)]
struct Listing {
    request: RequestId,
    root: PathBuf,
    cancel: Arc<AtomicBool>,
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 実行中のプロジェクトGrep。破棄すると走査を打ち切らせる。
#[derive(Debug)]
struct GrepRun {
    request: RequestId,
    cancel: Arc<AtomicBool>,
    /// 検索語を変えずに検索し直している。結果が届いたら、選択していた一致を選び直す。
    keep_selection: bool,
}

impl Drop for GrepRun {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// ワークスペースシンボルの検索で、結果を待つ段階（ADR-0053）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymbolSearch {
    /// [`WorkspaceEffect::ScheduleWorkspaceSymbolSearch`] の待ち時間が過ぎるまで、言語サーバーへ
    /// 送らない。
    Scheduled(RequestId),
    /// IMEの変換中に待ち時間が過ぎた。変換を終えるまで送らない。
    Held,
    /// 送った要求の応答を待っている。
    Sent,
}

/// 候補の列挙、絞り込み、Grepや検索の結果を待つ間に受け付けた操作。
#[derive(Debug, Default)]
struct Deferred {
    /// 結果が届いた後に適用する、選択の移動量。
    moves: isize,
    /// 結果が届いた後に、選択した候補を確定する。
    accept: bool,
}

#[derive(Debug)]
pub(super) struct Picker {
    pub(super) kind: Overlay,
    pub(super) query: String,
    pub(super) composition: Option<Composition>,
    candidates: Candidates,
    /// 確定したときの移動先。Grep以外では `candidates` と同じ順に並ぶ。
    targets: Vec<Target>,
    /// 検索語に一致した候補の位置。順位の高い順。
    matches: Vec<usize>,
    /// `matches` 内の選択位置。
    selected: usize,
    matcher: FuzzyMatcher,
    listing: Option<Listing>,
    /// 結果を待っている絞り込み。
    filter: Option<RequestId>,
    /// 結果を待っているGrep。
    grep: Option<GrepRun>,
    /// 結果を待っているワークスペースシンボルの検索。
    symbol_search: Option<SymbolSearch>,
    /// 直前に失敗したワークスペースシンボルの検索の理由。後の検索が成功したら、同じ表示を消す。
    symbol_search_failure: Option<String>,
    /// `Ctrl+r` で切り替える、Grepの正規表現の照合（ADR-0054）。
    pub(super) regex: bool,
    /// 最新のGrepかワークスペースシンボルの検索を要求した時点の、開いている文書の本文の
    /// バージョン。
    searched: Vec<(DocumentId, DocumentRevision)>,
    /// 診断の一覧を最後に作った時点の状態。
    pub(super) diagnostics_stamp: Option<DiagnosticsStamp>,
    /// シンボルの一覧とコードアクションの一覧が指す文書と、その本文のバージョン。
    symbols_of: Option<(DocumentId, DocumentRevision)>,
    deferred: Deferred,
    truncated: bool,
    error: Option<String>,
}

impl Picker {
    fn new(kind: Overlay) -> Self {
        Self {
            kind,
            query: String::new(),
            composition: None,
            candidates: Candidates::default(),
            targets: Vec::new(),
            matches: Vec::new(),
            selected: 0,
            matcher: FuzzyMatcher::new(),
            listing: None,
            filter: None,
            grep: None,
            symbol_search: None,
            symbol_search_failure: None,
            regex: false,
            searched: Vec::new(),
            diagnostics_stamp: None,
            symbols_of: None,
            deferred: Deferred::default(),
            truncated: false,
            error: None,
        }
    }

    fn set_items(&mut self, items: Vec<(String, Target)>) {
        let (labels, targets): (Vec<String>, Vec<Target>) = items.into_iter().unzip();
        self.candidates = Candidates::new(labels);
        self.targets = targets;
        self.matches.clear();
    }

    /// Grepの一致は、絞り込まずにすべて候補にする。
    fn set_hits(&mut self, hits: Vec<GrepHit>) {
        self.matches = (0..hits.len()).collect();
        self.targets = hits.into_iter().map(Target::Hit).collect();
        self.selected = 0;
    }

    /// Grepの結果を反映する。
    fn apply_hits(&mut self, hits: Vec<GrepHit>, keep_selection: bool) {
        let previous = match self.selected_target() {
            Some(Target::Hit(hit)) if keep_selection => Some((hit.clone(), self.selected)),
            _ => None,
        };
        self.set_hits(hits);
        let Some((previous, row)) = previous else {
            return;
        };
        match self.row_of_hit(&previous) {
            Some(found) => self.selected = found,
            None => {
                self.selected = row.min(self.matches.len().saturating_sub(1));
                // 選んでいた一致がなくなったため、待っていた確定で別の一致へ移らない。
                self.deferred.accept = false;
            }
        }
    }

    /// `previous` と同じ一致の行。行の増減に備えて、同じファイルの同じ内容のうち、最も近い行を
    /// 選び、同じ行では開始位置が最も近いものを選ぶ。`z*` などの一致は、同じ行で内容が同じに
    /// なる。未保存になるとパスの表記が変わるため、ファイルはラベルで比べる。
    fn row_of_hit(&self, previous: &GrepHit) -> Option<usize> {
        self.targets
            .iter()
            .enumerate()
            .filter_map(|(row, target)| match target {
                Target::Hit(hit)
                    if hit.label == previous.label
                        && hit.snippet == previous.snippet
                        && hit.highlight == previous.highlight =>
                {
                    let lines = hit.line.abs_diff(previous.line);
                    Some((lines, hit.byte_col.abs_diff(previous.byte_col), row))
                }
                _ => None,
            })
            .min()
            .map(|(.., row)| row)
    }

    /// その場で絞り込む。実行中の絞り込みの結果は使わなくなる。
    fn refilter_now(&mut self) {
        self.matches = match self.kind {
            // 重要度の順と、文書に現れる順を保つ。
            Overlay::DiagnosticsPicker
            | Overlay::DocumentSymbolPicker
            | Overlay::CodeActionPicker => self.matcher.filter(&self.query, self.candidates.iter()),
            _ => self.matcher.rank(&self.query, self.candidates.iter()),
        };
        self.selected = 0;
        self.filter = None;
    }

    /// 検索欄の一部を置き換える。検索欄は1行のため、改行は空白にする。
    fn replace_query(&mut self, range: Range<usize>, text: &str) {
        let floor = |mut index: usize| {
            index = index.min(self.query.len());
            while !self.query.is_char_boundary(index) {
                index -= 1;
            }
            index
        };
        let start = floor(range.start);
        let end = floor(range.end).max(start);
        self.query
            .replace_range(start..end, &text.replace(['\n', '\r'], " "));
    }

    /// 検索語の末尾の1文字を消す。消す文字がなければ `false`。
    fn delete_backward(&mut self) -> bool {
        let last = crop::Rope::from(self.query.as_str())
            .graphemes()
            .next_back()
            .map(|grapheme| grapheme.len());
        let Some(len) = last else {
            return false;
        };
        self.query.truncate(self.query.len() - len);
        true
    }

    /// 選択を `offset` 行動かす。端では反対の端へ移る。
    fn select_by(&mut self, offset: isize) {
        if !self.matches.is_empty() {
            let len = self.matches.len() as isize;
            self.selected = (self.selected as isize + offset).rem_euclid(len) as usize;
        }
    }

    /// 現在の検索語に対する候補が、まだそろっていないか。
    fn is_waiting(&self) -> bool {
        self.listing.is_some()
            || self.filter.is_some()
            || self.grep.is_some()
            || self.symbol_search.is_some()
    }

    /// 利用者の選択の移動。結果を待っている間は、届いた候補に対して適用する。
    fn move_selection(&mut self, offset: isize) {
        if self.is_waiting() {
            self.deferred.moves += offset;
        } else {
            self.select_by(offset);
        }
    }

    fn selected_target(&self) -> Option<&Target> {
        let &index = self.matches.get(self.selected)?;
        self.targets.get(index)
    }

    /// 候補を差し替える。選択していた候補が残っていれば選び直す。
    fn replace_items(&mut self, items: Vec<(String, Target)>, fallback: Option<Target>) {
        let selected = self.selected_target().cloned().or(fallback);
        self.set_items(items);
        self.refilter_now();
        self.selected = selected
            .and_then(|selected| {
                self.matches
                    .iter()
                    .position(|&index| self.targets[index] == selected)
            })
            .unwrap_or(0);
    }

    /// 診断の一覧の候補を差し替える。選択していた診断が残っていれば選び直し、なくなっていれば
    /// 一覧の同じ順番の候補を選ぶ。候補が減ってその順番がなければ、末尾を選ぶ。
    pub(super) fn replace_diagnostics(
        &mut self,
        items: Vec<(String, ListedDiagnostic)>,
        truncated: bool,
    ) {
        let previous = match self.selected_target() {
            Some(Target::Diagnostic(diagnostic)) => Some(diagnostic.clone()),
            _ => None,
        };
        let row = self.selected;
        self.set_items(
            items
                .into_iter()
                .map(|(label, diagnostic)| (label, Target::Diagnostic(diagnostic)))
                .collect(),
        );
        self.truncated = truncated;
        self.refilter_now();
        self.selected = previous
            .and_then(|previous| {
                self.matches.iter().position(|&index| {
                    matches!(&self.targets[index], Target::Diagnostic(d) if d.is_same(&previous))
                })
            })
            .unwrap_or_else(|| row.min(self.matches.len().saturating_sub(1)));
    }
}

impl Workspace {
    /// 起動時のカレントディレクトリ。無名バッファだけを開いているときのファイル名検索の
    /// ルートにする。
    pub fn set_initial_directory(&mut self, directory: PathBuf) {
        self.initial_directory = Some(directory);
    }

    pub fn overlay(&self) -> Option<Overlay> {
        self.picker
            .as_ref()
            .map(|picker| picker.kind)
            .or_else(|| self.replace_preview().map(|_| Overlay::ReplacePreview))
            .or_else(|| self.edit_review().map(|_| Overlay::EditPreview))
    }

    /// 結果が届いたら候補を確定する状態か。
    pub(super) fn is_picker_accepting(&self) -> bool {
        self.picker
            .as_ref()
            .is_some_and(|picker| picker.deferred.accept)
    }

    /// ファイル名検索を開く（`Cmd+P`、`<Space>f`）。
    pub fn open_file_picker(&mut self) {
        self.open_picker_from_outside(Overlay::FilePicker);
    }

    /// 開いているタブの一覧を開く（`<Space>b`）。
    pub fn open_buffer_picker(&mut self) {
        self.open_picker_from_outside(Overlay::BufferPicker);
    }

    fn open_picker_from_outside(&mut self, kind: Overlay) {
        let canceled = self.cancel_waiting_quit();
        self.clear_status();
        self.open_picker(kind);
        if canceled {
            self.report_canceled_quit();
        }
    }

    pub(super) fn open_picker(&mut self, kind: Overlay) {
        if self.overlay() == Some(kind) {
            return;
        }
        if self.abandon_project_replace() && !self.showing_save_error {
            self.status_message = Some("Replace canceled, nothing changed".to_string());
        }
        // 直前の入力先の未確定文字列と、入力途中のキー列は持ち越さない（ADR-0010）。
        self.active_view_mut().clear_composition();
        self.cancel_command_line();
        self.close_edit_review();
        self.vim.on_focus_lost();
        self.git.drop_pending();
        self.file_tree.drop_pending();
        self.picker = Some(Picker::new(kind));
        self.picker_generation += 1;
        match kind {
            Overlay::FilePicker => self.start_listing(),
            Overlay::BufferPicker => self.refresh_buffer_picker(),
            // 検索語を入力するまで検索しない。
            Overlay::GrepPicker => {}
            // 候補は [`Self::open_location_picker`]、[`Self::open_symbol_picker`]、
            // [`Self::open_code_action_picker`] が設定する。
            Overlay::LocationPicker(_)
            | Overlay::DocumentSymbolPicker
            | Overlay::CodeActionPicker => {}
            // 置換プレビューと確認画面はピッカーではないため、この関数では開かない。
            Overlay::ReplacePreview | Overlay::EditPreview => {}
            Overlay::WorkspaceSymbolPicker => self.schedule_symbol_search(),
            Overlay::DiagnosticsPicker => self.refresh_diagnostics_picker(),
        }
    }

    /// 位置の候補の一覧を開く。`truncated` は、上限を超えた候補を除いたことを表す。
    pub(super) fn open_location_picker(
        &mut self,
        kind: LocationPickerKind,
        targets: Vec<LocationTarget>,
        truncated: bool,
    ) {
        self.open_picker(Overlay::LocationPicker(kind));
        let items = targets
            .into_iter()
            .map(|target| {
                let path = self.relative_to_workspace_root(&target.path);
                let label = format!("{path}:{}", target.line + 1);
                (label, Target::Location(target))
            })
            .collect();
        if let Some(picker) = &mut self.picker {
            picker.truncated = truncated;
            picker.set_items(items);
            picker.refilter_now();
        }
    }

    /// アクティブな文書のシンボルの一覧を開く。`symbols` は行の文字列と、行が指す位置。
    pub(super) fn open_symbol_picker(
        &mut self,
        symbols: Vec<(String, ByteOffset)>,
        truncated: bool,
    ) {
        let document = self.view().document_id();
        let revision = self.document().revision();
        self.open_picker(Overlay::DocumentSymbolPicker);
        let items = symbols
            .into_iter()
            .map(|(label, at)| (label, Target::Symbol { document, at }))
            .collect();
        if let Some(picker) = &mut self.picker {
            picker.symbols_of = Some((document, revision));
            picker.truncated = truncated;
            picker.set_items(items);
            picker.refilter_now();
        }
    }

    /// アクティブな文書のコードアクションの一覧を開く。
    pub(super) fn open_code_action_picker(&mut self, actions: Vec<CodeAction>) {
        let document = self.view().document_id();
        let revision = self.document().revision();
        self.open_picker(Overlay::CodeActionPicker);
        let items = actions
            .into_iter()
            .map(|action| {
                let label = format!("{:<8}  {}", action.kind, action.title);
                (label, Target::CodeAction(Arc::new(action.value)))
            })
            .collect();
        if let Some(picker) = &mut self.picker {
            // 候補の編集は一覧を作った時点の本文を指すため、本文が変わると閉じる。
            picker.symbols_of = Some((document, revision));
            picker.set_items(items);
            picker.refilter_now();
        }
    }

    /// 現在の検索語のワークスペースシンボルを、待ち時間の後で要求する。前の検索語の要求は
    /// 取り消す。
    fn schedule_symbol_search(&mut self) {
        self.cancel_lsp_slot(LspRequestSlot::WorkspaceSearch);
        let searched = self.document_revisions();
        let request = self.alloc_request_id();
        let Some(picker) = &mut self.picker else {
            return;
        };
        picker.searched = searched;
        picker.symbol_search = Some(SymbolSearch::Scheduled(request));
        picker.error = None;
        self.effects
            .push(WorkspaceEffect::ScheduleWorkspaceSymbolSearch { request });
    }

    /// `request` の待ち時間が過ぎた検索を、応答を待つ状態にする。後の検索語の待ち時間が始まった
    /// 後や、ピッカーを閉じた後は `false`。IMEの変換中も `false` を返し、変換を終えるまで保留
    /// する。
    pub(super) fn begin_symbol_search(&mut self, request: RequestId) -> bool {
        let Some(picker) = self
            .picker
            .as_mut()
            .filter(|picker| picker.symbol_search == Some(SymbolSearch::Scheduled(request)))
        else {
            return false;
        };
        if picker.composition.is_some() {
            picker.symbol_search = Some(SymbolSearch::Held);
            return false;
        }
        picker.symbol_search = Some(SymbolSearch::Sent);
        true
    }

    /// IMEの変換中に保留した検索を、変換を終えていれば待ち時間から始め直す。
    pub(super) fn resume_held_symbol_search(&mut self) {
        if self.picker.as_ref().is_some_and(|picker| {
            picker.symbol_search == Some(SymbolSearch::Held) && picker.composition.is_none()
        }) {
            self.schedule_symbol_search();
        }
    }

    /// 開いている文書の本文が検索の後に変わると、ワークスペースシンボルの候補の位置がずれる
    /// ため、候補と、確定などの保留中の操作を捨てて検索し直す。検索し直した場合は `true`。
    pub(super) fn restart_stale_symbol_search(&mut self) -> bool {
        if self.overlay() != Some(Overlay::WorkspaceSymbolPicker) || !self.searched_text_changed() {
            return false;
        }
        if let Some(picker) = &mut self.picker {
            picker.deferred = Deferred::default();
            picker.truncated = false;
            picker.set_items(Vec::new());
            picker.selected = 0;
        }
        self.schedule_symbol_search();
        true
    }

    /// ワークスペースシンボルの検索結果を一覧にする。`symbols` は、行の文字列、行の末尾にある
    /// 位置の表記の文字数、移動先。
    pub(super) fn set_symbol_results(
        &mut self,
        symbols: Vec<(String, usize, LocationTarget)>,
        truncated: bool,
    ) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let items = symbols
            .into_iter()
            .map(|(label, location_chars, target)| {
                let target = Target::WorkspaceSymbol {
                    target,
                    location_chars,
                };
                (label, target)
            })
            .collect();
        picker.symbol_search = None;
        if let Some(failure) = picker.symbol_search_failure.take()
            && !self.showing_save_error
            && self.status_message.as_ref() == Some(&failure)
        {
            self.status_message = None;
        }
        picker.truncated = truncated;
        picker.set_items(items);
        // 言語サーバーが検索語で絞り込むため、届いた順にすべて並べる。
        picker.matches = (0..picker.targets.len()).collect();
        picker.selected = 0;
        self.apply_deferred();
    }

    /// ワークスペースシンボルの検索を終えられなかった理由を、一覧に表示する。前の検索語の候補は
    /// 残さない。
    pub(super) fn fail_symbol_search(&mut self, message: &str) {
        let Some(picker) = self
            .picker
            .as_mut()
            .filter(|picker| picker.kind == Overlay::WorkspaceSymbolPicker)
        else {
            return;
        };
        picker.symbol_search = None;
        picker.deferred = Deferred::default();
        picker.truncated = false;
        picker.set_items(Vec::new());
        picker.selected = 0;
        picker.error = Some(message.to_string());
        picker.symbol_search_failure = Some(message.to_string());
    }

    /// シンボルの一覧を開いた後に本文が変わるか文書が閉じると、候補の位置がずれるため、一覧を
    /// 閉じる。
    pub(super) fn close_stale_symbol_picker(&mut self) {
        let Some((document, revision)) = self.picker.as_ref().and_then(|picker| picker.symbols_of)
        else {
            return;
        };
        if self
            .documents
            .get(&document)
            .is_none_or(|entry| entry.document.revision() != revision)
        {
            self.close_picker();
        }
    }

    pub(super) fn close_picker(&mut self) {
        self.picker = None;
    }

    fn start_listing(&mut self) {
        let root = self.workspace_root();
        let excludes = SearchExcludes::new(self.config());
        let request = self.alloc_request_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let Some(picker) = &mut self.picker else {
            return;
        };
        picker.listing = Some(Listing {
            request,
            root: root.clone(),
            cancel: cancel.clone(),
        });
        self.effects.push(WorkspaceEffect::ListFiles {
            request,
            root,
            excludes,
            limit: FILE_LIMIT,
            cancel,
        });
    }

    pub(super) fn on_files_listed(
        &mut self,
        request: RequestId,
        result: Result<FileListing, FileIoError>,
    ) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let Some(listing) = picker.listing.take_if(|l| l.request == request) else {
            return;
        };
        match result {
            Ok(found) => {
                if found.truncated {
                    picker.truncated = true;
                    self.status_message = Some(format!(
                        "File list truncated at {} files",
                        found.files.len()
                    ));
                }
                let items = found
                    .files
                    .into_iter()
                    .map(|path| {
                        let label = path.to_string_lossy().into_owned();
                        (label, Target::File(listing.root.join(&path)))
                    })
                    .collect();
                picker.set_items(items);
                self.refilter_picker();
                self.apply_deferred();
            }
            Err(err) => {
                picker.deferred = Deferred::default();
                let message = format!("Failed to list files: {err}");
                picker.error = Some(message.clone());
                self.status_message = Some(message);
            }
        }
    }

    /// 検索語か候補が変わった後に絞り込み直す。ファイルは件数が多いため、UIスレッドの外で
    /// 絞り込む（ADR-0009）。タブ、位置の候補、診断、シンボルの一覧はその場で絞り込む。
    fn refilter_picker(&mut self) {
        let request = self.alloc_request_id();
        let Some(picker) = &mut self.picker else {
            return;
        };
        // 検索語が空なら全候補が並ぶだけなので、結果を待たせない。
        if matches!(
            picker.kind,
            Overlay::BufferPicker
                | Overlay::LocationPicker(_)
                | Overlay::DiagnosticsPicker
                | Overlay::DocumentSymbolPicker
                | Overlay::CodeActionPicker
        ) || picker.query.trim().is_empty()
            || picker.candidates.is_empty()
        {
            picker.refilter_now();
            return;
        }
        picker.filter = Some(request);
        self.effects.push(WorkspaceEffect::FilterFiles {
            request,
            query: picker.query.clone(),
            candidates: picker.candidates.clone(),
        });
    }

    pub(super) fn on_files_filtered(&mut self, request: RequestId, matches: Vec<usize>) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if picker.filter.take_if(|filter| *filter == request).is_none() {
            return;
        }
        picker.matches = matches;
        picker.selected = 0;
        self.apply_deferred();
    }

    /// 候補がそろっていれば、待つ間に受け付けた操作を適用する。
    fn apply_deferred(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if picker.is_waiting() {
            return;
        }
        let Deferred { moves, accept } = std::mem::take(&mut picker.deferred);
        picker.select_by(moves);
        if accept {
            self.accept_picker();
        }
    }

    /// 検索語を変更した後に呼ぶ。変更前の検索語に対する操作は破棄する。
    fn on_query_changed(&mut self) {
        self.picker_generation += 1;
        if let Some(picker) = &mut self.picker {
            picker.deferred = Deferred::default();
        }
        match self.overlay() {
            Some(Overlay::GrepPicker) => self.start_grep(false),
            Some(Overlay::WorkspaceSymbolPicker) => self.schedule_symbol_search(),
            _ => self.refilter_picker(),
        }
    }

    /// Grepのピッカーが開いていれば、検索語を変えずに検索し直す。選択と、結果を待つ操作は保つ。
    pub(super) fn rerun_grep(&mut self) {
        if self.overlay() == Some(Overlay::GrepPicker) {
            self.start_grep(true);
        }
    }

    /// 外部の変更の再読み込みや整形で、Grepの後に本文が変わると結果の行がずれるため、検索し直す。
    pub(super) fn refresh_grep(&mut self) {
        if self.searched_text_changed() {
            self.rerun_grep();
        }
    }

    /// 最新の検索を要求した後に、開いている文書の本文が変わったか、文書を閉じた。
    fn searched_text_changed(&self) -> bool {
        self.picker.as_ref().is_some_and(|picker| {
            picker.searched.iter().any(|(id, revision)| {
                self.documents
                    .get(id)
                    .is_none_or(|entry| entry.document.revision() != *revision)
            })
        })
    }

    /// 開いている文書と、その本文のバージョン。
    fn document_revisions(&self) -> Vec<(DocumentId, DocumentRevision)> {
        self.document_ids()
            .into_iter()
            .map(|id| (id, self.documents[&id].document.revision()))
            .collect()
    }

    /// 現在の検索語のGrepを要求する。実行中のGrepは打ち切る。
    fn start_grep(&mut self, keep_selection: bool) {
        let root = self.workspace_root();
        let overlays = self.grep_overlays();
        let excludes = SearchExcludes::new(self.config());
        let searched = self.document_revisions();
        let request = self.alloc_request_id();
        let Some(picker) = &mut self.picker else {
            return;
        };
        // 前の検索語の結果が届く前なら、表示中の行の選択は引き継がない。
        let keep_selection =
            keep_selection && picker.grep.as_ref().is_none_or(|grep| grep.keep_selection);
        picker.searched = searched;
        picker.grep = None;
        // 入力の途中の不正な正規表現は、走査せずに理由を表示する。
        picker.error = (picker.regex && !picker.query.is_empty())
            .then(|| regex_engine::compile(&picker.query, CaseSensitivity::Smart).err())
            .flatten()
            .map(|error| error.to_string());
        if picker.query.is_empty() || picker.error.is_some() {
            picker.set_hits(Vec::new());
            picker.truncated = false;
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        picker.grep = Some(GrepRun {
            request,
            cancel: cancel.clone(),
            keep_selection,
        });
        self.effects.push(WorkspaceEffect::GrepProject {
            request,
            root,
            query: picker.query.clone(),
            regex: picker.regex,
            overlays,
            excludes,
            limit: GREP_HIT_LIMIT,
            cancel,
        });
    }

    /// Grepでディスクの代わりに検索する、未保存の名前付き文書。
    fn grep_overlays(&self) -> Vec<GrepOverlay> {
        self.document_ids()
            .into_iter()
            .filter_map(|id| {
                let entry = &self.documents[&id];
                let file = entry.file.as_ref()?;
                entry.document.is_dirty().then(|| GrepOverlay {
                    canonical_path: file.canonical_path.clone(),
                    label: self.relative_to_workspace_root(&file.path),
                    snapshot: entry.document.snapshot(),
                })
            })
            .collect()
    }

    pub(super) fn on_project_grepped(
        &mut self,
        request: RequestId,
        result: Result<GrepResult, FileIoError>,
    ) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let Some(run) = picker.grep.take_if(|grep| grep.request == request) else {
            return;
        };
        match result {
            Ok(found) => {
                picker.truncated = found.truncated;
                picker.error = found.error;
                picker.apply_hits(found.hits, run.keep_selection);
                self.apply_deferred();
            }
            Err(err) => {
                picker.deferred = Deferred::default();
                picker.set_hits(Vec::new());
                picker.truncated = false;
                picker.error = Some(format!("Failed to search: {err}"));
            }
        }
    }

    pub(super) fn replace_picker_query(&mut self, range: Range<usize>, text: &str) {
        if let Some(picker) = &mut self.picker {
            picker.replace_query(range, text);
            self.on_query_changed();
        }
    }

    /// タブ一覧の候補を、現在のタブに合わせる。
    pub(super) fn refresh_buffer_picker(&mut self) {
        if self.overlay() != Some(Overlay::BufferPicker) {
            return;
        }
        let items = self
            .tabs()
            .iter()
            .map(|&view| {
                let entry = &self.documents[&self.views[&view].document_id()];
                let label = entry.file.as_ref().map_or_else(
                    || "[No Name]".to_string(),
                    |file| self.relative_to_workspace_root(&file.path),
                );
                (label, Target::Tab(view))
            })
            .collect();
        let active = Target::Tab(self.active_view_id());
        if let Some(picker) = &mut self.picker {
            picker.replace_items(items, Some(active));
        }
    }

    pub(super) fn relative_to_workspace_root(&self, path: &Path) -> String {
        let path = absolute(path);
        path.strip_prefix(self.workspace_root())
            .unwrap_or(&path)
            .display()
            .to_string()
    }

    /// ピッカーが開いている間は、すべてのキーをピッカーが消費する。
    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) -> VimOutcome {
        if self.composition().is_some() {
            return VimOutcome::PassToIme;
        }
        let ctrl = key.modifiers.ctrl;
        let Some(picker) = &mut self.picker else {
            return VimOutcome::Ignored;
        };
        // 確定を待つ間の入力は、確定する候補を変えないように捨てる。Escでは閉じられる。
        if picker.deferred.accept && key.code != KeyCode::Escape {
            return VimOutcome::Consumed;
        }
        match key.code {
            KeyCode::Escape => self.close_picker(),
            // 結果を待つ間の候補は現在の検索語に対応しないため、届いてから確定する。
            KeyCode::Enter if picker.is_waiting() => picker.deferred.accept = true,
            KeyCode::Enter => self.accept_picker(),
            KeyCode::Backspace => {
                if picker.delete_backward() {
                    self.on_query_changed();
                }
            }
            KeyCode::Up => picker.move_selection(-1),
            KeyCode::Down => picker.move_selection(1),
            KeyCode::Char('p' | 'k') if ctrl => picker.move_selection(-1),
            KeyCode::Char('n' | 'j') if ctrl => picker.move_selection(1),
            KeyCode::Char('r') if ctrl && picker.kind == Overlay::GrepPicker => {
                picker.regex = !picker.regex;
                self.on_query_changed();
            }
            KeyCode::Char('h') if ctrl && picker.kind == Overlay::GrepPicker => {
                self.start_replacement_input();
            }
            KeyCode::Char(_) if !ctrl && !key.modifiers.meta => {
                return VimOutcome::ExpectTextInput;
            }
            _ => {}
        }
        VimOutcome::Consumed
    }

    fn accept_picker(&mut self) {
        // 本文が変わった後は、古い位置へ移らない。
        self.close_stale_symbol_picker();
        if self.restart_stale_symbol_search() {
            return;
        }
        let Some(target) = self
            .picker
            .as_ref()
            .and_then(|picker| picker.selected_target().cloned())
        else {
            return;
        };
        self.close_picker();
        if let Target::Diagnostic(diagnostic) = &target
            && !self.documents.contains_key(&diagnostic.document())
        {
            return;
        }
        match &target {
            // ワークスペースシンボルは、定義ジャンプと同じく保存の失敗の表示を残して移る。
            Target::WorkspaceSymbol { .. } => {}
            // コードアクションは、ほかの言語サーバーの操作と同じく保存の失敗の表示を残す。
            Target::CodeAction(_) if self.showing_save_error => {}
            _ => self.clear_status(),
        }
        // 選んだタブやファイルを表示するため、Gitビューからは本文へ戻る。
        self.pane_focus = PaneFocus::Editor;
        match target {
            Target::Tab(view) => self.record_jump_by(|ws| ws.activate_view(view)),
            Target::File(path) => {
                // 別の文書を開く場合は、読み込み結果を表示中のタブへ反映できるように先に
                // Normalモードへ戻る。
                if self.find_document(&path) != Some(self.view().document_id()) {
                    self.leave_active_view();
                }
                self.open_path(&path, None, None);
            }
            Target::Hit(hit) => {
                let position = TargetPosition::Byte {
                    line: hit.line,
                    byte_col: hit.byte_col,
                };
                // 検索の後に削除されたファイルは、空の新しいファイルとして開かない。
                self.open_existing(hit.path, Some(position));
            }
            Target::Location(target) => self.jump_to_location(target),
            Target::Diagnostic(diagnostic) => self.jump_to_listed_diagnostic(&diagnostic),
            Target::Symbol { document, at } => self.jump_to_offset(document, at),
            Target::WorkspaceSymbol { target, .. } => self.jump_to_location(target),
            Target::CodeAction(action) => self.run_code_action(&action),
        }
    }

    pub fn picker(&self) -> Option<PickerState> {
        let picker = self.picker.as_ref()?;
        let buffer = crate::TextBuffer::from_text(&picker.query);
        let text = VirtualText::new(&buffer, picker.composition.as_ref());
        let query = text.text_for_utf16_range(0..text.utf16_len()).0;
        let preedit = picker.composition.as_ref().map(|composition| {
            let start = composition.replace_range.start.0;
            start..start + composition.text.len()
        });
        let cursor = picker
            .composition
            .as_ref()
            .map_or(query.len(), |composition| {
                composition.replace_range.start.0 + composition.selected_range.end
            });
        Some(PickerState {
            query,
            preedit,
            cursor,
            selected: (!picker.matches.is_empty()).then_some(picker.selected),
            matched: picker.matches.len(),
            total: picker.targets.len(),
            loading: picker.listing.is_some(),
            filtering: picker.filter.is_some()
                || picker.grep.is_some()
                || picker.symbol_search.is_some(),
            truncated: picker.truncated,
            regex: picker.regex,
            error: picker.error.clone(),
        })
    }

    /// 一致した候補のうち `range` 番目の行。範囲外の部分は無視する。
    pub fn picker_rows(&mut self, range: Range<usize>) -> Vec<PickerRow> {
        let Some(picker) = &mut self.picker else {
            return Vec::new();
        };
        let end = range.end.min(picker.matches.len());
        (range.start.min(end)..end)
            .map(|row| {
                let index = picker.matches[row];
                let mut diagnostic = None;
                let mut location_suffix_chars = None;
                let entry = match &picker.targets[index] {
                    Target::Tab(view) => self
                        .views
                        .get(view)
                        .map(|view| &self.documents[&view.document_id()]),
                    Target::File(_)
                    | Target::Location(_)
                    | Target::Symbol { .. }
                    | Target::CodeAction(_) => None,
                    Target::Diagnostic(listed) => {
                        diagnostic = Some(listed.row);
                        None
                    }
                    Target::WorkspaceSymbol { location_chars, .. } => {
                        location_suffix_chars = Some(*location_chars);
                        None
                    }
                    Target::Hit(hit) => return hit_row(hit, row == picker.selected),
                };
                let candidate = picker.candidates.get(index);
                PickerRow {
                    label: candidate.text().to_string(),
                    highlights: picker.matcher.positions(&picker.query, candidate),
                    selected: row == picker.selected,
                    dirty: entry.is_some_and(|entry| entry.document.is_dirty()),
                    external_conflict: entry.is_some_and(|entry| entry.disk != DiskState::InSync),
                    deleted: entry.is_some_and(|entry| entry.disk == DiskState::Deleted),
                    diagnostic,
                    location_suffix_chars,
                }
            })
            .collect()
    }
}

/// Grepの一致の行。`相対パス:行番号  一致行` の形にして、一致した文字を強調する。`^` や `z*` などの
/// 空の一致は、同じ行の一致を区別できるように `相対パス:行番号:何文字目` にして、位置の次の1文字を
/// 強調する。
fn hit_row(hit: &GrepHit, selected: bool) -> PickerRow {
    let mut snippet = hit.snippet.clone();
    let mut matched = hit.highlight.clone();
    let mut location = format!(":{}", hit.line + 1);
    if matched.is_empty() {
        location = format!("{location}:{}", hit.column);
        // 行末には強調する文字がないため、何文字目かだけで示す。
        if let Some(next) = snippet[matched.start..].graphemes(true).next() {
            matched.end += next.len();
            // 空白は色を付けても見えないため、記号に置き換える。
            if next.chars().all(char::is_whitespace) {
                snippet.replace_range(matched.clone(), "␣");
                matched.end = matched.start + "␣".len();
            }
        }
    }
    let path_columns = HIT_LOCATION_COLUMNS.saturating_sub(location.len());
    let prefix = format!("{}{location}  ", fit_path(&hit.label, path_columns));
    let start = prefix.chars().count() + snippet[..matched.start].chars().count();
    let end = start + snippet[matched].chars().count();
    PickerRow {
        label: prefix + &snippet,
        highlights: (start..end).collect(),
        selected,
        dirty: false,
        external_conflict: false,
        deleted: false,
        diagnostic: None,
        location_suffix_chars: None,
    }
}
