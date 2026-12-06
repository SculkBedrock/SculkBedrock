//! 控制台驱动：欢迎屏选择器与等待（由 `driver.rs` 拆出；在 `crate::driver` 重新导出）。
//!
//! Console driver: welcome-screen selector and wait (split from `driver.rs`; re-exported at `crate::driver`).

use super::*;

/// Welcome screen target frame interval (ms, about 30fps): fullscreen truecolor
/// repaints saturate software terminals at 60fps.
pub(super) const WELCOME_FRAME_MS: u64 = 33;

/// Next frame interval: at least `budget`, and never shorter than the last write cost
/// (a slow terminal lowers the frame rate instead of starving event polling).
pub(crate) fn next_frame_interval(budget: Duration, last_write: Duration) -> Duration {
    budget.max(last_write)
}

/// 诊断用欢迎屏按键延迟轨迹（`SC_CONSOLE_WELCOME_TRACE=<path>`）。
///
/// 记录轮询等待/唤醒、drain 结果与绘制耗时，用于定位退出延迟。
/// 未设置时零开销。
///
/// Diagnostic welcome-screen key latency trace (`SC_CONSOLE_WELCOME_TRACE=<path>`).
///
/// Records poll wait/wakeup, drain results, and paint cost to locate exit delays.
/// Zero cost when unset.
pub(super) struct WelcomeTrace {
    f: Option<std::io::BufWriter<std::fs::File>>,
    t0: std::time::Instant,
}

impl WelcomeTrace {
    fn open(t0: std::time::Instant) -> Self {
        let f = std::env::var_os("SC_CONSOLE_WELCOME_TRACE").and_then(|p| {
            std::fs::File::create(p).ok().map(std::io::BufWriter::new)
        });
        Self { f, t0 }
    }

    fn ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    fn log(&mut self, msg: &str) {
        let t = self.ms();
        if let Some(f) = self.f.as_mut() {
            use std::io::Write as _;
            let _ = writeln!(f, "t={t} {msg}");
            let _ = f.flush(); // flush per line so the log survives a crash
        }
    }
}

/// 欢迎屏入口阶段（决定首次运行先提示按任意键，还是已初始化用户先放启动页）。
///
/// Welcome-screen entry stage: returning/forced users always play the centered
/// startup page (`Auto`) first; uninitialized users always start with the
/// press-any-key welcome prompt (`Prompt`) before language selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WelcomeEntryStage {
    /// 已初始化/强制语言用户：先播放居中的启动欢迎页面。
    ///
    /// Initialized or forced-lang user: play the centered startup page first.
    Auto,
    /// 未初始化用户：显示欢迎页并提示按键打开语言选择器。
    ///
    /// Uninitialized user: show the welcome prompt before opening language selection.
    Prompt,
}

/// 启动页面结束（播完或按键跳过）后的下一步动作。
///
/// Next step once the `Auto` startup page completes or is skipped by a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoOutcome {
    /// 缺少版本包：进入版本包下载界面。
    EnterPack,
    /// 已有版本包：直接播退场动画进入控制台。
    Dismiss,
}

/// 判断欢迎屏入口阶段（任何情况都不再用版本包界面覆盖初始化/启动页）。
///
/// Decides the welcome-screen entry stage without ever letting the pack stage
/// bypass the initial prompt/language flow or the returning startup page.
///
/// - `chosen_before`: 是否存在语言选择标记
/// - `forced_lang`: 是否通过环境变量强制了语言
pub(crate) fn welcome_entry_stage(chosen_before: bool, forced_lang: bool) -> WelcomeEntryStage {
    if chosen_before || forced_lang {
        WelcomeEntryStage::Auto
    } else {
        WelcomeEntryStage::Prompt
    }
}

/// 判断启动页面结束后是否进入版本包下载阶段。
///
/// Decides whether the `Auto` startup page transitions into the pack-download
/// stage or dismisses straight to the console.
pub(crate) fn next_stage_after_auto(pack_needed: bool) -> AutoOutcome {
    if pack_needed {
        AutoOutcome::EnterPack
    } else {
        AutoOutcome::Dismiss
    }
}

/// Welcome-screen exit condition.
///
/// `dismissed` is the first-key time in ms; when this returns true the caller stops waiting
/// without painting again.
pub(crate) fn welcome_should_exit(age_ms: u64, dismissed_ms: Option<u64>) -> bool {
    match dismissed_ms {
        Some(d) => age_ms.saturating_sub(d) >= crate::welcome::WELCOME_EXIT_MS,
        None => false,
    }
}

/// 交给宿主的欢迎屏选择结果（一次性）。
///
/// Welcome-screen choice handed to the host (one-shot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WelcomeChoice {
    /// Canonical locale code (`en-US` / `zh-CN`).
    pub lang: String,
    /// 选中的版本包目录名（`None` = 不下载；本地已有包或用户跳过）。
    ///
    /// Chosen version-pack directory name (`None` = skip: a local pack exists or
    /// the user dismissed the stage).
    pub pack: Option<String>,
    /// 欢迎屏内是否已由 `PackDownloadProvider` 完成下载与解包（避免宿主重复下载）。
    ///
    /// True when the welcome screen's [`crate::PackDownloadProvider`] already
    /// downloaded and extracted `pack` (so the host does not download it twice).
    pub pack_installed: bool,
    /// Daily-quote subtitle enabled (selector checkbox, Chinese only —
    /// confirming English forces this off).
    pub hitokoto: bool,
}

/// Selector navigation with wraparound.
pub(crate) fn select_move(selected: usize, delta: i32, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    (selected as i32 + delta).rem_euclid(count as i32) as usize
}

/// 选择器焦点：语言列表，或每日一句勾选行。
///
/// Selector focus: the language list, or the daily-quote checkbox row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectFocus {
    List,
    Quote,
}

/// 语言选择器的交互状态。
///
/// 勾选框只在高亮中文选项时存在；默认关闭，确认英文时强制关闭。
///
/// Language-selector interaction state.
///
/// The quote checkbox exists only while a Chinese option is highlighted;
/// it defaults off and English confirms force it off.
#[derive(Debug)]
pub(crate) struct SelectMenu {
    pub selected: usize,
    pub focus: SelectFocus,
    pub hitokoto: bool,
}

/// 选择器按键结果。
///
/// Selector key outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectAction {
    Confirm,
    Back,
    Updated,
}

impl SelectMenu {
    pub(crate) fn new(selected: usize) -> Self {
        Self {
            selected,
            focus: SelectFocus::List,
            hitokoto: false,
        }
    }

    /// Vertical step shared by arrows and `k/j` (`delta` −1 up, +1 down).
    ///
    /// Vertical keys leave the checkbox (focus back to the list, highlight
    /// stays); down through a highlighted Chinese option parks focus on the
    /// checkbox. Horizontal travel lives in [`SelectMenu::key`] (`←→`).
    fn step(&mut self, delta: i32, count: usize, zh_index: Option<usize>) {
        if self.focus == SelectFocus::Quote {
            self.focus = SelectFocus::List;
        } else if delta < 0 {
            self.selected = select_move(self.selected, -1, count);
        } else if zh_index.is_some_and(|z| self.selected == z) {
            self.focus = SelectFocus::Quote;
        } else {
            self.selected = select_move(self.selected, 1, count);
        }
    }

    /// Handle one key (`zh_index`: position of zh-CN in the order, `None` =
    /// no Chinese option, so no checkbox). `Ctrl+C` never reaches here (the
    /// caller dismisses first).
    pub(crate) fn key(
        &mut self,
        count: usize,
        zh_index: Option<usize>,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> SelectAction {
        match code {
            // Primary button acts contextually: on the checkbox it checks the
            // box, on the language list it confirms the whole selector.
            KeyCode::Enter => {
                if self.focus == SelectFocus::Quote {
                    self.hitokoto = !self.hitokoto;
                    SelectAction::Updated
                } else {
                    SelectAction::Confirm
                }
            }
            KeyCode::Esc => SelectAction::Back,
            KeyCode::Char(' ') if modifiers.is_empty() => {
                if self.focus == SelectFocus::Quote {
                    self.hitokoto = !self.hitokoto;
                    SelectAction::Updated
                } else {
                    SelectAction::Confirm
                }
            }
            KeyCode::Up => {
                self.step(-1, count, zh_index);
                SelectAction::Updated
            }
            KeyCode::Down => {
                self.step(1, count, zh_index);
                SelectAction::Updated
            }
            KeyCode::Left | KeyCode::Right => {
                // Directional travel between the boxes (quote box sits right):
                // Right enters it from a highlighted Chinese option, Left
                // returns; anywhere else these keys are a no-op.
                if self.focus == SelectFocus::Quote {
                    if code == KeyCode::Left {
                        self.focus = SelectFocus::List;
                    }
                } else if code == KeyCode::Right
                    && zh_index.is_some_and(|z| self.selected == z)
                {
                    self.focus = SelectFocus::Quote;
                }
                SelectAction::Updated
            }
            KeyCode::Char(c) if c.eq_ignore_ascii_case(&'k') => {
                self.step(-1, count, zh_index);
                SelectAction::Updated
            }
            KeyCode::Char(c) if c.eq_ignore_ascii_case(&'j') => {
                self.step(1, count, zh_index);
                SelectAction::Updated
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                let idx = (c as usize).saturating_sub('1' as usize);
                if idx < count {
                    self.selected = idx;
                    self.focus = SelectFocus::List;
                }
                SelectAction::Updated
            }
            _ => SelectAction::Updated,
        }
    }
}

/// Effective quote flag on confirm: the checkbox counts only for Chinese
/// (confirming English forces it off).
pub(crate) fn effective_hitokoto(menu: &SelectMenu, zh_index: Option<usize>) -> bool {
    zh_index.is_some_and(|z| menu.selected == z) && menu.hitokoto
}

/// `Ctrl+C` enters the console directly in any welcome stage (never saves a choice).
pub(crate) fn is_ctrl_c(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('c' | 'C'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// Action returned by [`PackController::on_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PackTransition {
    None,
    Updated,
    FetchList { from_archive: bool },
    SwitchProxy { index: usize, refetch: bool },
    StartDownload { pack: String },
    ConfirmStatic { pack: String },
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PackState {
    Loading { from_archive: bool },
    Ready { items: Vec<String>, selected: usize },
    Empty,
    ListError { error: String },
    Downloading {
        pack: String,
        started_at: std::time::Instant,
    },
    DownloadError { pack: String, error: String },
}

/// 版本包界面键盘焦点：左侧版本包面板，或右侧 GitHub 代理选择框。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackFocus {
    Left,
    Proxy,
}

/// Pure state machine for the welcome screen's version-pack download stage.
///
/// Decoupled from terminal IO so transitions can be unit-tested deterministically.
#[derive(Debug)]
pub(crate) struct PackController {
    state: PackState,
    cached_items: Vec<String>,
    has_provider: bool,
    proxies: Vec<String>,
    proxy_selected: usize,
    proxy_cursor: usize,
    focus: PackFocus,
}

impl PackController {
    #[cfg(test)]
    pub(crate) fn new(static_items: &[String], has_provider: bool) -> Self {
        Self::new_with_proxies(static_items, has_provider, Vec::new(), 0)
    }

    pub(crate) fn new_with_proxies(
        static_items: &[String],
        has_provider: bool,
        proxies: Vec<String>,
        proxy_selected: usize,
    ) -> Self {
        let clamped_proxy = if proxies.is_empty() {
            0
        } else {
            proxy_selected % proxies.len()
        };
        if has_provider {
            Self {
                state: PackState::Loading {
                    from_archive: false,
                },
                cached_items: static_items.to_vec(),
                has_provider: true,
                proxies,
                proxy_selected: clamped_proxy,
                proxy_cursor: clamped_proxy,
                focus: PackFocus::Left,
            }
        } else if !static_items.is_empty() {
            Self {
                state: PackState::Ready {
                    items: static_items.to_vec(),
                    selected: 0,
                },
                cached_items: static_items.to_vec(),
                has_provider: false,
                proxies,
                proxy_selected: clamped_proxy,
                proxy_cursor: clamped_proxy,
                focus: PackFocus::Left,
            }
        } else {
            Self {
                state: PackState::Empty,
                cached_items: Vec::new(),
                has_provider: false,
                proxies,
                proxy_selected: clamped_proxy,
                proxy_cursor: clamped_proxy,
                focus: PackFocus::Left,
            }
        }
    }

    /// Current proxy selector view data (`None` when no proxies were provided).
    pub(crate) fn proxy_info(&self) -> Option<crate::welcome::PackProxyInfo> {
        if self.proxies.is_empty() {
            None
        } else {
            let count = self.proxies.len();
            Some(crate::welcome::PackProxyInfo {
                options: self.proxies.clone(),
                selected: self.proxy_selected % count,
                cursor: self.proxy_cursor % count,
                focused: self.focus == PackFocus::Proxy
                    && !matches!(self.state, PackState::Downloading { .. }),
            })
        }
    }

    fn apply_proxy_selection(&mut self) -> PackTransition {
        let count = self.proxies.len();
        if count == 0 {
            self.focus = PackFocus::Left;
            return PackTransition::None;
        }
        self.proxy_selected = self.proxy_cursor % count;
        self.focus = PackFocus::Left;
        let refetch = self.has_provider
            && matches!(
                self.state,
                PackState::Loading { .. } | PackState::Empty | PackState::ListError { .. }
            );
        if refetch {
            self.state = PackState::Loading {
                from_archive: false,
            };
        }
        PackTransition::SwitchProxy {
            index: self.proxy_selected,
            refetch,
        }
    }

    fn handle_proxy_key(&mut self, code: KeyCode) -> PackTransition {
        let count = self.proxies.len();
        if count == 0 {
            self.focus = PackFocus::Left;
            return PackTransition::Updated;
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => {
                self.proxy_cursor = select_move(self.proxy_cursor, -1, count);
                PackTransition::Updated
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => {
                self.proxy_cursor = select_move(self.proxy_cursor, 1, count);
                PackTransition::Updated
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                let idx = (c as usize).saturating_sub('1' as usize);
                if idx < count {
                    self.proxy_cursor = idx;
                    PackTransition::Updated
                } else {
                    PackTransition::None
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.apply_proxy_selection(),
            KeyCode::Left | KeyCode::Esc | KeyCode::Tab => {
                self.focus = PackFocus::Left;
                self.proxy_cursor = self.proxy_selected;
                PackTransition::Updated
            }
            _ => PackTransition::None,
        }
    }

    /// Apply the result of a remote pack-list fetch.
    pub(crate) fn on_listed(&mut self, result: Result<Vec<String>, String>) {
        match result {
            Ok(items) if !items.is_empty() => {
                self.cached_items = items.clone();
                self.state = PackState::Ready { items, selected: 0 };
            }
            Ok(_) => {
                self.cached_items.clear();
                self.state = PackState::Empty;
            }
            Err(error) => {
                self.state = PackState::ListError { error };
            }
        }
    }

    /// Transition to [`PackState::DownloadError`] when installing `pack` fails.
    pub(crate) fn on_download_failed(&mut self, pack: String, error: String) {
        self.focus = PackFocus::Left;
        self.state = PackState::DownloadError { pack, error };
    }

    /// Handle one key press while the pack download stage is visible.
    pub(crate) fn on_key(&mut self, code: KeyCode) -> PackTransition {
        if matches!(self.state, PackState::Downloading { .. }) {
            self.focus = PackFocus::Left;
            return PackTransition::None;
        }
        if self.focus == PackFocus::Proxy {
            return self.handle_proxy_key(code);
        }
        if matches!(
            code,
            KeyCode::Right | KeyCode::Tab | KeyCode::Char('m') | KeyCode::Char('M')
        ) && !self.proxies.is_empty()
        {
            self.focus = PackFocus::Proxy;
            self.proxy_cursor = self.proxy_selected;
            return PackTransition::Updated;
        }
        match &mut self.state {
            PackState::Loading { .. } => match code {
                KeyCode::Esc => PackTransition::Skip,
                _ => PackTransition::None,
            },
            PackState::Ready { items, selected } => {
                let count = items.len();
                if count == 0 {
                    return match code {
                        KeyCode::Esc => PackTransition::Skip,
                        _ => PackTransition::None,
                    };
                }
                match code {
                    KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => {
                        *selected = select_move(*selected, -1, count);
                        PackTransition::Updated
                    }
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => {
                        *selected = select_move(*selected, 1, count);
                        PackTransition::Updated
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        let idx = (c as usize).saturating_sub('1' as usize);
                        if idx < count {
                            *selected = idx;
                            PackTransition::Updated
                        } else {
                            PackTransition::None
                        }
                    }
                    KeyCode::Enter => {
                        let pack = items[*selected % count].clone();
                        if self.has_provider {
                            self.state = PackState::Downloading {
                                pack: pack.clone(),
                                started_at: std::time::Instant::now(),
                            };
                            PackTransition::StartDownload { pack }
                        } else {
                            PackTransition::ConfirmStatic { pack }
                        }
                    }
                    KeyCode::Char('r') | KeyCode::Char('R') if self.has_provider => {
                        self.state = PackState::Loading {
                            from_archive: false,
                        };
                        PackTransition::FetchList {
                            from_archive: false,
                        }
                    }
                    KeyCode::Esc => PackTransition::Skip,
                    _ => PackTransition::None,
                }
            }
            PackState::Empty | PackState::ListError { .. } => match code {
                KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Enter if self.has_provider => {
                    self.state = PackState::Loading {
                        from_archive: false,
                    };
                    PackTransition::FetchList {
                        from_archive: false,
                    }
                }
                KeyCode::Char('a') | KeyCode::Char('A') if self.has_provider => {
                    self.state = PackState::Loading { from_archive: true };
                    PackTransition::FetchList { from_archive: true }
                }
                KeyCode::Esc => PackTransition::Skip,
                _ => PackTransition::None,
            },
            PackState::Downloading { .. } => PackTransition::None,
            PackState::DownloadError { pack, .. } => {
                let pack_name = pack.clone();
                match code {
                    KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Enter
                        if self.has_provider =>
                    {
                        self.state = PackState::Downloading {
                            pack: pack_name.clone(),
                            started_at: std::time::Instant::now(),
                        };
                        PackTransition::StartDownload { pack: pack_name }
                    }
                    KeyCode::Char('b') | KeyCode::Char('B') => {
                        if !self.cached_items.is_empty() {
                            self.state = PackState::Ready {
                                items: self.cached_items.clone(),
                                selected: 0,
                            };
                            PackTransition::Updated
                        } else if self.has_provider {
                            self.state = PackState::Loading {
                                from_archive: false,
                            };
                            PackTransition::FetchList {
                                from_archive: false,
                            }
                        } else {
                            self.state = PackState::Empty;
                            PackTransition::Updated
                        }
                    }
                    KeyCode::Esc => PackTransition::Skip,
                    _ => PackTransition::None,
                }
            }
        }
    }

    pub(crate) fn to_view_state(&self, now: std::time::Instant) -> crate::welcome::PackViewState {
        use crate::welcome::PackViewState;
        match &self.state {
            PackState::Loading { from_archive } => PackViewState::Loading {
                from_archive: *from_archive,
            },
            PackState::Ready { items, selected } => PackViewState::Ready {
                items: items.clone(),
                selected: *selected,
            },
            PackState::Empty => PackViewState::Empty,
            PackState::ListError { error } => PackViewState::ListError {
                error: error.clone(),
                archive_available: self.has_provider,
            },
            PackState::Downloading { pack, started_at } => PackViewState::Downloading {
                pack: pack.clone(),
                elapsed_ms: now.saturating_duration_since(*started_at).as_millis() as u64,
            },
            PackState::DownloadError { pack, error } => PackViewState::DownloadError {
                pack: pack.clone(),
                error: error.clone(),
            },
        }
    }
}

enum PackWorkerMsg {
    Listed {
        generation: u64,
        result: Result<Vec<String>, String>,
    },
    Downloaded {
        generation: u64,
        pack: String,
        result: Result<String, String>,
    },
}

/// Bounded single-flight background worker for welcome-screen pack probing and downloading.
struct PackWorker {
    provider: Option<Arc<dyn crate::config::PackDownloadProvider>>,
    tx: std::sync::mpsc::SyncSender<PackWorkerMsg>,
    rx: std::sync::mpsc::Receiver<PackWorkerMsg>,
    in_flight: bool,
    generation: u64,
}

impl PackWorker {
    fn new(provider: Option<Arc<dyn crate::config::PackDownloadProvider>>) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        Self {
            provider,
            tx,
            rx,
            in_flight: false,
            generation: 0,
        }
    }

    fn switch_proxy(&mut self, index: usize, refetch: bool) {
        if let Some(provider) = self.provider.as_ref() {
            provider.select_proxy(index);
        }
        if refetch {
            // Bump generation so any slow in-flight direct probe is safely discarded on completion.
            self.generation = self.generation.wrapping_add(1);
            self.in_flight = false;
            self.start_list(false);
        }
    }

    fn start_list(&mut self, from_archive: bool) {
        if self.in_flight {
            return;
        }
        let Some(provider) = self.provider.clone() else {
            return;
        };
        let tx = self.tx.clone();
        self.in_flight = true;
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        let result = std::thread::Builder::new()
            .name("sc-pack-probe".into())
            .spawn(move || {
                let res = if from_archive {
                    provider.list_packs_from_archive()
                } else {
                    provider.list_packs()
                };
                let _ = tx.try_send(PackWorkerMsg::Listed {
                    generation: gen,
                    result: res,
                });
            });
        if let Err(err) = result {
            self.in_flight = false;
            let _ = self.tx.try_send(PackWorkerMsg::Listed {
                generation: gen,
                result: Err(format!("无法启动版本包探测线程: {err}")),
            });
        }
    }

    fn start_download(&mut self, pack: String) {
        if self.in_flight {
            return;
        }
        let Some(provider) = self.provider.clone() else {
            return;
        };
        let tx = self.tx.clone();
        self.in_flight = true;
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        let name_for_err = pack.clone();
        let result = std::thread::Builder::new()
            .name("sc-pack-dl".into())
            .spawn(move || {
                let res = provider.download_pack(&pack);
                let _ = tx.try_send(PackWorkerMsg::Downloaded {
                    generation: gen,
                    pack,
                    result: res,
                });
            });
        if let Err(err) = result {
            self.in_flight = false;
            let _ = self.tx.try_send(PackWorkerMsg::Downloaded {
                generation: gen,
                pack: name_for_err,
                result: Err(format!("无法启动版本包下载线程: {err}")),
            });
        }
    }

    fn try_recv(&mut self) -> Option<PackWorkerMsg> {
        while let Ok(msg) = self.rx.try_recv() {
            let msg_gen = match &msg {
                PackWorkerMsg::Listed { generation, .. }
                | PackWorkerMsg::Downloaded { generation, .. } => *generation,
            };
            if msg_gen == self.generation {
                self.in_flight = false;
                return Some(msg);
            }
        }
        None
    }
}

/// Welcome wait (on GUI startup): repaints flowing effects toward 30fps.
///
/// Stages (first run: prompt, then the language selector; returning runs skip both):
/// first run shows logo, blobs and press-any-key; any key opens the selector
/// (`Ctrl+C` enters directly instead, choosing nothing). The selector lists
/// options on the left with blobs gliding right: `↑↓/k/j` move (wrapping),
/// `1-9` jump, `←→` travels between the language list and the right-hand
/// daily-quote checkbox (Chinese only; `Space`/`Enter` on the box checks it,
/// `Enter`/`Space` on the list confirms and plays the exit flight),
/// `Esc` backs out to the prompt. A returning run (choice already saved) shows logo and
/// blobs only and auto-dismisses after `WELCOME_AUTO_DISMISS_MS` into the
/// exit flight; any key skips the hold.
///
/// When no local version pack exists (`pack_items` non-empty or `pack_provider`
/// present), a pack-download stage follows language selection (or opens directly
/// on returning runs) so missing packs never go unnoticed.
pub(super) fn welcome_wait(
    handle: &ConsoleHandle,
    forced_lang: Option<String>,
    initial_lang: String,
    pack_items: &[String],
    pack_provider: Option<Arc<dyn crate::config::PackDownloadProvider>>,
    initial_hitokoto: bool,
) -> String {
    use std::io::Write as _;
    use crate::config::{
        create_chosen_marker, has_chosen_marker, normalize_lang, selector_order, MARKER_FILE_NAME,
    };
    use crate::welcome::{WelcomeView, WELCOME_AUTO_DISMISS_MS};
    let mut out = std::io::stdout();
    let _ = out.write_all(b"\x1b[?25l");
    let _ = out.flush();
    let t0 = std::time::Instant::now();
    let budget = Duration::from_millis(WELCOME_FRAME_MS);
    let mut dismissed_ms: Option<u64> = None;
    // Session language: override wins, else the host-provided initial
    // (`server_properties.toml`), else the default. Updated on selector confirm.
    let forced = forced_lang.and_then(|s| normalize_lang(&s));
    let mut lang = forced.clone().unwrap_or(initial_lang);
    // Selector state: `None` = prompt stage. The marker means a past run chose.
    let chosen_before = has_chosen_marker();
    let pack_needed = !pack_items.is_empty() || pack_provider.is_some();
    let entry = welcome_entry_stage(chosen_before, forced.is_some());
    // 未初始化：Prompt -> Select -> (若缺包则 Pack)；已初始化：Auto 启动页 -> (若缺包则 Pack)。
    // Uninitialized: Prompt -> Select -> (Pack if needed); initialized: Auto -> (Pack if needed).
    let mut auto_mode = entry == WelcomeEntryStage::Auto;
    let mut selecting: Option<u64> = None;
    let mut pack_stage = false;
    let mut pending_lang: Option<(String, bool)> = None;
    let mut lang_chosen_this_run = false;
    let proxy_options = pack_provider
        .as_ref()
        .map(|p| p.proxy_options())
        .unwrap_or_default();
    let initial_proxy = pack_provider
        .as_ref()
        .map(|p| p.selected_proxy())
        .unwrap_or(0);
    let mut pack_ctrl = PackController::new_with_proxies(
        pack_items,
        pack_provider.is_some(),
        proxy_options,
        initial_proxy,
    );
    let mut pack_worker = PackWorker::new(pack_provider);
    if pack_needed {
        // Start probing remote packs immediately in background so the list is
        // already ready (or actively loading in the TUI) without pre-UI stalls.
        pack_worker.start_list(false);
    }
    let order = selector_order();
    let zh_index = order.iter().position(|c| c == crate::config::LANG_ZH_CN);
    let mut menu = SelectMenu::new(order.iter().position(|c| c == &lang).unwrap_or(0));
    // Next frame time; paints immediately, pushes back when writes are slow (never catches up).
    let mut next_paint = std::time::Instant::now();
    let mut trace = WelcomeTrace::open(t0);
    trace.log("TEMP-DIAG welcome_wait start");
    loop {
        if !handle.is_running() {
            trace.log("TEMP-DIAG not running, break");
            break;
        }
        // Drain completed background pack operations (never blocks UI frames).
        while let Some(msg) = pack_worker.try_recv() {
            match msg {
                PackWorkerMsg::Listed { result, .. } => {
                    pack_ctrl.on_listed(result);
                    if pack_stage {
                        next_paint = std::time::Instant::now();
                    }
                }
                PackWorkerMsg::Downloaded { pack, result, .. } => match result {
                    Ok(_) => {
                        let (code, quote_on) = pending_lang
                            .clone()
                            .unwrap_or_else(|| (lang.clone(), false));
                        if (lang_chosen_this_run || !chosen_before)
                            && create_chosen_marker().is_err()
                        {
                            log::warn!(
                                "[sc_console] cannot record language choice ({}), continuing unsaved",
                                MARKER_FILE_NAME,
                            );
                        }
                        handle.set_welcome_choice(WelcomeChoice {
                            lang: code.clone(),
                            pack: Some(pack.clone()),
                            pack_installed: true,
                            hitokoto: quote_on,
                        });
                        lang = code;
                        dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                        next_paint = std::time::Instant::now();
                        trace.log(&format!(
                            "TEMP-DIAG pack downloaded lang={lang} pack={pack} dismissed={dismissed_ms:?}"
                        ));
                    }
                    Err(error) => {
                        pack_ctrl.on_download_failed(pack, error);
                        next_paint = std::time::Instant::now();
                    }
                },
            }
        }
        let age = t0.elapsed().as_millis() as u64;
        // Exit animation done: hand over without painting (avoids one extra black flash).
        if welcome_should_exit(age, dismissed_ms) {
            trace.log(&format!(
                "TEMP-DIAG exit anim done age={age} dismissed={dismissed_ms:?}"
            ));
            break;
        }
        // Returning run: after the startup hold (or key skip), open pack download
        // if a pack is needed, otherwise dismiss into the exit flight.
        if auto_mode && dismissed_ms.is_none() && age >= WELCOME_AUTO_DISMISS_MS {
            match next_stage_after_auto(pack_needed) {
                AutoOutcome::EnterPack => {
                    auto_mode = false;
                    pack_stage = true;
                    selecting = Some(age);
                    pending_lang = Some((lang.clone(), initial_hitokoto));
                    menu = SelectMenu::new(0);
                    next_paint = std::time::Instant::now();
                    trace.log(&format!("TEMP-DIAG auto -> pack age={age}"));
                }
                AutoOutcome::Dismiss => {
                    dismissed_ms = Some(age);
                    trace.log(&format!("TEMP-DIAG auto dismiss age={age}"));
                }
            }
        }
        // Wait for the next frame time or the next event, whichever comes first.
        let wait = next_paint.saturating_duration_since(std::time::Instant::now());
        if event::poll(wait).unwrap_or(false) {
            // Bounded collect (resize/mouse ignored here, repaint covers them).
            let batch = drain_events(|| match event::poll(std::time::Duration::ZERO) {
                Ok(false) => None,
                Ok(true) => event::read().ok(),
                Err(_) => None,
            });
            let keys = batch.keys;
            trace.log(&format!(
                "TEMP-DIAG event wait={}ms n={} dismissed={dismissed_ms:?} selecting={selecting:?}",
                wait.as_millis(),
                keys.len(),
            ));
            let mut skip_exit = false;
            for key in &keys {
                // A key while already dismissed: skip the exit flight at once.
                if dismissed_ms.is_some() {
                    trace.log("TEMP-DIAG second key, skip exit");
                    skip_exit = true;
                    break;
                }
                if is_ctrl_c(key) {
                    // Enter directly, choosing nothing (existing contract).
                    dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                    selecting = None;
                    trace.log(&format!(
                        "TEMP-DIAG ctrl-c dismissed={dismissed_ms:?}"
                    ));
                    continue;
                }
                if auto_mode {
                    let now_ms = t0.elapsed().as_millis() as u64;
                    match next_stage_after_auto(pack_needed) {
                        AutoOutcome::EnterPack => {
                            // Key skips the startup hold and enters the pack screen;
                            // break the key loop so a double-tap cannot confirm blindly.
                            auto_mode = false;
                            pack_stage = true;
                            selecting = Some(now_ms);
                            pending_lang = Some((lang.clone(), initial_hitokoto));
                            menu = SelectMenu::new(0);
                            next_paint = std::time::Instant::now();
                            trace.log(&format!("TEMP-DIAG auto key -> pack age={now_ms}"));
                            break;
                        }
                        AutoOutcome::Dismiss => {
                            dismissed_ms = Some(now_ms);
                            continue;
                        }
                    }
                }
                if selecting.is_some() {
                    if pack_stage {
                        match pack_ctrl.on_key(key.code) {
                            PackTransition::None => {}
                            PackTransition::Updated => {
                                next_paint = std::time::Instant::now();
                            }
                            PackTransition::FetchList { from_archive } => {
                                pack_worker.start_list(from_archive);
                                next_paint = std::time::Instant::now();
                            }
                            PackTransition::SwitchProxy { index, refetch } => {
                                pack_worker.switch_proxy(index, refetch);
                                next_paint = std::time::Instant::now();
                            }
                            PackTransition::StartDownload { pack } => {
                                pack_worker.start_download(pack);
                                next_paint = std::time::Instant::now();
                            }
                            PackTransition::ConfirmStatic { pack } => {
                                let (code, quote_on) = pending_lang
                                    .clone()
                                    .unwrap_or_else(|| (lang.clone(), false));
                                if (lang_chosen_this_run || !chosen_before)
                                    && create_chosen_marker().is_err()
                                {
                                    log::warn!(
                                        "[sc_console] cannot record language choice ({}), continuing unsaved",
                                        MARKER_FILE_NAME,
                                    );
                                }
                                handle.set_welcome_choice(WelcomeChoice {
                                    lang: code.clone(),
                                    pack: Some(pack.clone()),
                                    pack_installed: false,
                                    hitokoto: quote_on,
                                });
                                lang = code;
                                dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                                trace.log(&format!(
                                    "TEMP-DIAG choice lang={lang} hitokoto={quote_on} pack={pack} dismissed={dismissed_ms:?}"
                                ));
                            }
                            PackTransition::Skip => {
                                // Esc = 跳过下载：如果本轮已选语言，依然保存语言选择。
                                let (code, quote_on) = pending_lang
                                    .clone()
                                    .unwrap_or_else(|| (lang.clone(), false));
                                if lang_chosen_this_run && create_chosen_marker().is_err() {
                                    log::warn!(
                                        "[sc_console] cannot record language choice ({}), continuing unsaved",
                                        MARKER_FILE_NAME,
                                    );
                                }
                                handle.set_welcome_choice(WelcomeChoice {
                                    lang: code.clone(),
                                    pack: None,
                                    pack_installed: false,
                                    hitokoto: quote_on,
                                });
                                lang = code;
                                dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                                trace.log("TEMP-DIAG pack stage skipped");
                            }
                        }
                        continue;
                    }
                    let count = order.len();
                    if count == 0 {
                        dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                        continue;
                    }
                    match menu.key(count, zh_index, key.code, key.modifiers) {
                        SelectAction::Confirm => {
                            let code = order[menu.selected % count].clone();
                            let quote_on = effective_hitokoto(&menu, zh_index);
                            lang_chosen_this_run = true;
                            // 还需要选版本包：先记住语言，切到第二阶段。
                            // A pack still needs choosing: remember the language
                            // and switch to the second stage.
                            if pack_needed {
                                lang = code.clone();
                                pending_lang = Some((code, quote_on));
                                pack_stage = true;
                                menu = SelectMenu::new(0);
                                // 保留语言阶段打开时的 select_enter_ms，避免光斑右移进度被重置回 0 导致背景跳变。
                                // Keep the original `select_enter_ms` from language selection so
                                // `shift_at` stays continuous and blobs never snap back left.
                                selecting.get_or_insert_with(|| t0.elapsed().as_millis() as u64);
                                next_paint = std::time::Instant::now();
                                trace.log("TEMP-DIAG pack stage opened");
                                continue;
                            }
                            // Marker first (pure flag, no id inside): later runs
                            // auto-enter. The choice itself travels to the host
                            // via the handle for `server_properties.toml`.
                            if create_chosen_marker().is_err() {
                                log::warn!(
                                    "[sc_console] cannot record language choice ({}), continuing unsaved",
                                    MARKER_FILE_NAME,
                                );
                            }
                            handle.set_welcome_choice(WelcomeChoice {
                                lang: code.clone(),
                                pack: None,
                                pack_installed: false,
                                hitokoto: quote_on,
                            });
                            lang = code;
                            dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                            trace.log(&format!(
                                "TEMP-DIAG choice lang={lang} hitokoto={quote_on} dismissed={dismissed_ms:?}"
                            ));
                        }
                        SelectAction::Back => {
                            selecting = None; // back out to the prompt
                            menu = SelectMenu::new(menu.selected);
                        }
                        SelectAction::Updated => {
                            // Repaint at once so highlight/toggle feel instant.
                            next_paint = std::time::Instant::now();
                        }
                    }
                    continue;
                }
                // Prompt stage, plain key: open the selector — unless already
                // chosen (marker) or overridden, then dismiss straight away.
                if !chosen_before && forced.is_none() {
                    selecting = Some(t0.elapsed().as_millis() as u64);
                    menu.focus = SelectFocus::List;
                    menu.hitokoto = false;
                    next_paint = std::time::Instant::now();
                    trace.log(&format!(
                        "TEMP-DIAG selector opened selecting={selecting:?}"
                    ));
                } else {
                    dismissed_ms = Some(t0.elapsed().as_millis() as u64);
                }
            }
            if skip_exit {
                break;
            }
            // Dismissal starts the flight at once (first flight frame paints now,
            // not at the next scheduled tick).
            if dismissed_ms.is_some() {
                next_paint = std::time::Instant::now();
            }
        }
        // Not at frame time yet (woken early by a non-key event): keep waiting without painting.
        if std::time::Instant::now() < next_paint {
            continue;
        }
        let (w, h) = size().unwrap_or((100, 30));
        let now = std::time::Instant::now();
        let age = t0.elapsed().as_millis() as u64;
        // Check exit once more before painting: skip the fully black final frame and hand over directly.
        if welcome_should_exit(age, dismissed_ms) {
            trace.log(&format!(
                "TEMP-DIAG exit anim done before paint age={age} {w}x{h}"
            ));
            break;
        }
        // Build the view after applying worker results and key events so state transitions render immediately.
        let view = if auto_mode {
            WelcomeView::auto()
        } else if let Some(enter) = selecting {
            if pack_stage {
                WelcomeView::pack_state(enter, pack_ctrl.to_view_state(now))
                    .with_pack_proxy(pack_ctrl.proxy_info())
            } else {
                let count = order.len().max(1);
                WelcomeView::select(
                    menu.selected % count,
                    enter,
                    menu.focus == SelectFocus::Quote,
                    menu.hitokoto,
                )
            }
        } else {
            WelcomeView::prompt()
        };
        let paint_t0 = std::time::Instant::now();
        let drew = crate::welcome::paint_welcome(
            &mut out,
            w,
            h,
            age,
            dismissed_ms,
            crate::ansi::style_enabled(),
            view,
        )
        .is_ok();
        let spent = paint_t0.elapsed();
        // Trace slow frames and the exit phase only; avoids spamming on normal frames.
        if spent > Duration::from_millis(50) || dismissed_ms.is_some() {
            trace.log(&format!(
                "TEMP-DIAG paint age={age} {w}x{h} spent={}ms dismissed={dismissed_ms:?}",
                spent.as_millis(),
            ));
        }
        next_paint = std::time::Instant::now() + next_frame_interval(budget, spent);
        if !drew {
            trace.log("TEMP-DIAG paint failed, break");
            break;
        }
    }
    // Release the host when welcome ends (key entry or exit request; never block loading).
    handle
        .inner
        .welcome_dismissed
        .store(true, Ordering::Relaxed);
    lang
}

#[cfg(test)]
mod entry_tests {
    use super::{
        next_stage_after_auto, welcome_entry_stage, AutoOutcome, PackController, PackTransition,
        WelcomeEntryStage as Stage,
    };
    use crate::welcome::PackViewState;
    use crossterm::event::KeyCode;

    #[test]
    fn uninitialized_always_enters_welcome_prompt_before_pack_stage() {
        // 未初始化时必须先经过欢迎页与语言选择，不能被版本包页面直接覆盖。
        assert_eq!(welcome_entry_stage(false, false), Stage::Prompt);
    }

    #[test]
    fn initialized_plays_startup_page_first_then_enters_pack_when_needed() {
        // 已初始化或强制语言时先进入启动页面（Auto），播完/跳过后再按需进入版本包下载页面。
        assert_eq!(welcome_entry_stage(true, false), Stage::Auto);
        assert_eq!(welcome_entry_stage(false, true), Stage::Auto);
        assert_eq!(welcome_entry_stage(true, true), Stage::Auto);
        assert_eq!(next_stage_after_auto(true), AutoOutcome::EnterPack);
        assert_eq!(next_stage_after_auto(false), AutoOutcome::Dismiss);
    }

    #[test]
    fn pack_controller_keeps_ui_visible_on_list_error_and_supports_retry_or_archive() {
        let mut ctrl = PackController::new(&[], true);
        let now = std::time::Instant::now();
        assert!(matches!(
            ctrl.to_view_state(now),
            PackViewState::Loading { from_archive: false }
        ));
        ctrl.on_listed(Err("timeout".to_string()));
        assert!(matches!(
            ctrl.to_view_state(now),
            PackViewState::ListError {
                archive_available: true,
                ..
            }
        ));
        assert_eq!(
            ctrl.on_key(KeyCode::Char('r')),
            PackTransition::FetchList { from_archive: false }
        );
        ctrl.on_listed(Err("403".to_string()));
        assert_eq!(
            ctrl.on_key(KeyCode::Char('a')),
            PackTransition::FetchList { from_archive: true }
        );
        ctrl.on_listed(Ok(vec![
            "Vanilla-1.26.40".to_string(),
            "Vanilla-1.27.0".to_string(),
        ]));
        assert_eq!(ctrl.on_key(KeyCode::Down), PackTransition::Updated);
        assert_eq!(
            ctrl.on_key(KeyCode::Enter),
            PackTransition::StartDownload {
                pack: "Vanilla-1.27.0".to_string()
            }
        );
        // Download failure stays in Pack stage, lets user retry or go back to cached list.
        ctrl.on_download_failed("Vanilla-1.27.0".to_string(), "network reset".to_string());
        assert!(matches!(
            ctrl.to_view_state(now),
            PackViewState::DownloadError { .. }
        ));
        assert_eq!(ctrl.on_key(KeyCode::Char('b')), PackTransition::Updated);
        assert!(matches!(
            ctrl.to_view_state(now),
            PackViewState::Ready { .. }
        ));
        assert_eq!(ctrl.on_key(KeyCode::Esc), PackTransition::Skip);
    }

    #[test]
    fn pack_controller_switches_mirrors_via_right_proxy_box_focus() {
        let proxies = vec![
            "直连 GitHub / Direct".to_string(),
            "国内代理: gh-proxy.org".to_string(),
            "国内代理: ghfast.top".to_string(),
        ];
        let mut ctrl = PackController::new_with_proxies(&[], true, proxies, 0);
        let now = std::time::Instant::now();
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.selected), Some(0));
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.focused), Some(false));

        // Loading 阶段按 → 将焦点移入右侧代理框，↑↓ 选择并回车确认后自动切回左侧并重拉。
        assert_eq!(ctrl.on_key(KeyCode::Right), PackTransition::Updated);
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.focused), Some(true));
        assert_eq!(ctrl.on_key(KeyCode::Down), PackTransition::Updated);
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.cursor), Some(1));
        assert_eq!(
            ctrl.on_key(KeyCode::Enter),
            PackTransition::SwitchProxy {
                index: 1,
                refetch: true
            }
        );
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.selected), Some(1));
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.focused), Some(false));

        // 列表失败时按 M 进入右侧代理框、选第 3 项并用空格确认。
        ctrl.on_listed(Err("timeout".to_string()));
        assert_eq!(ctrl.on_key(KeyCode::Char('m')), PackTransition::Updated);
        assert_eq!(ctrl.on_key(KeyCode::Char('3')), PackTransition::Updated);
        assert_eq!(
            ctrl.on_key(KeyCode::Char(' ')),
            PackTransition::SwitchProxy {
                index: 2,
                refetch: true
            }
        );
        assert!(matches!(
            ctrl.to_view_state(now),
            PackViewState::Loading { from_archive: false }
        ));

        // 列表就绪时在右侧框按 ← 返回左侧且不改已生效代理；确认代理也不清除列表。
        ctrl.on_listed(Ok(vec!["Vanilla-1.26.60".to_string()]));
        assert_eq!(ctrl.on_key(KeyCode::Right), PackTransition::Updated);
        assert_eq!(ctrl.on_key(KeyCode::Up), PackTransition::Updated);
        assert_eq!(ctrl.on_key(KeyCode::Left), PackTransition::Updated);
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.selected), Some(2));
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.focused), Some(false));

        assert_eq!(ctrl.on_key(KeyCode::Right), PackTransition::Updated);
        assert_eq!(ctrl.on_key(KeyCode::Up), PackTransition::Updated);
        assert_eq!(
            ctrl.on_key(KeyCode::Enter),
            PackTransition::SwitchProxy {
                index: 1,
                refetch: false
            }
        );
        assert!(matches!(
            ctrl.to_view_state(now),
            PackViewState::Ready { .. }
        ));

        // 下载中锁定不可切换至右侧代理框。
        assert_eq!(
            ctrl.on_key(KeyCode::Enter),
            PackTransition::StartDownload {
                pack: "Vanilla-1.26.60".to_string()
            }
        );
        assert_eq!(ctrl.on_key(KeyCode::Right), PackTransition::None);
        assert_eq!(ctrl.proxy_info().as_ref().map(|p| p.focused), Some(false));
    }
}
