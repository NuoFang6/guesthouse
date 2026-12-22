//! A machine's page while it is being installed, when that failed, and once it is ready: the machine's
//! screen with how far it is, and beside it the steps, or the account to sign in with. It stands in for
//! the machine's tabs (Mac host).

use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::areas::new_machine_view::parts::{Mark, mark};
use crate::components::{BtnKind, DivWhenExt, chip, clickable_btn, large_btn, state_dot, surface};
use crate::icon_tiles;
use crate::local::NEWS;
use crate::model::{
    InstallProgressPhase, InstallProgressVm, InstallStepVm, MachineStatus, MachineVm, UiAction,
};
use crate::overview::stop_button;
use crate::theme::{AccentColor, BackdropMode, CustomThemeColors, Palette, ThemeFlavor};
use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Rgba, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    WindowAppearance, div, img, px, relative,
};

const SCREEN_CORNER: f32 = 20.0;
const TILE: f32 = 60.0;
/// The words on the screen are no wider than this.
const WORDS: f32 = 460.0;
/// A step's part of the bar on the screen.
const PART: f32 = 34.0;
const PART_HEIGHT: f32 = 5.0;
/// Said of Windows with our driver in it.
const TEST_MODE: &str = "This copy of Windows runs in test mode so it can load the Guesthouse graphics \
                         driver. Windows says \"Test Mode\" in the corner of its desktop.";

/// What every part of the page draws with.
struct Page<'a> {
    m: &'a MachineVm,
    install: &'a InstallProgressVm,
    p: &'a Palette,
    cx: &'a PageCx<'a>,
}

impl Page<'_> {
    /// A click that sends `actions`, in their order.
    fn on(&self, actions: Vec<UiAction>) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let emit = (self.cx.emit)();
        move |_, window, app| {
            for action in &actions {
                emit(action.clone(), window, app);
            }
        }
    }

    fn open_screen(&self) -> UiAction {
        UiAction::OpenScreen(self.m.key().to_owned())
    }

    /// A button of the page's head.
    fn button(&self, id: &'static str, label: &str, kind: BtnKind, actions: Vec<UiAction>) -> AnyElement {
        large_btn(id, label, kind, true, self.p, self.on(actions)).into_any_element()
    }
}

fn mac_act(action: MacUiAction) -> UiAction {
    UiAction::Dialogs(DialogsAction::Mac(action))
}

/// The page of `m`, whose installation stands as `install` says.
///
/// The screen is where Overview's is and as large, so that nothing moves once the machine is ready.
pub(crate) fn render_install_view(m: &MachineVm, install: &InstallProgressVm, cx: &PageCx) -> Div {
    let page = Page { m, install, p: cx.p, cx };
    let above = if cx.model.news.is_some() { NEWS } else { 0.0 };
    div().w_full().min_w_0().flex().flex_col().gap(px(cx.room.gap())).child(head(&page)).child(
        div()
            .w_full()
            .h(px(cx.room.stage(above)))
            .flex()
            .gap(px(16.0))
            .child(screen(&page))
            .children(side(&page)),
    )
}

/// The machine, how it stands, and what can be done now, the main thing last.
fn head(page: &Page) -> Div {
    let (p, m, install) = (page.p, page.m, page.install);
    let say = |words: String, color: Rgba, dot: Rgba| {
        chip(p).text_color(color).child(div().size(px(7.0)).rounded_full().bg(dot)).child(words)
    };
    // While the system installs by itself nothing else stops a machine that hangs.
    let power = || {
        (m.can_stop && !m.power_menu.is_empty())
            .then(|| stop_button(m, page.cx))
            .into_iter()
            .collect::<Vec<_>>()
    };
    let (state, buttons) = match &install.phase {
        InstallProgressPhase::Running => {
            let words = install.percent.map_or("Installing".to_owned(), |percent| format!("{percent}%"));
            let mut buttons = power();
            if install.can_cancel {
                let cancel = vec![UiAction::CancelInstall(m.key().to_owned())];
                buttons.push(page.button("inst-cancel", "Cancel Install", BtnKind::Secondary, cancel));
            }
            if install.can_watch_screen {
                let watch = vec![page.open_screen()];
                buttons.push(page.button("inst-watch-screen", "Watch It Install", BtnKind::Primary, watch));
            }
            // The dot every machine under way has, whatever this one's own status is by now.
            let under_way = MachineStatus::Installing { percent: None, label: String::new() };
            (say(words, p.amber, state_dot(&under_way, p)), buttons)
        }
        InstallProgressPhase::Failed { .. } => {
            let mut buttons = power();
            // The tabs and the machine's menu, which have it else, are not here.
            if m.can_delete {
                let ask = vec![UiAction::AskDeleteMachine(m.key().to_owned())];
                buttons.push(page.button("inst-delete", "Delete Machine…", BtnKind::Secondary, ask));
            }
            (say("Install Failed".to_owned(), p.red, p.red), buttons)
        }
        InstallProgressPhase::Done { .. } => {
            let seen = || mac_act(MacUiAction::MarkInstallSeen);
            let buttons = vec![
                page.button("inst-show-machine", "Show the Machine", BtnKind::Secondary, vec![seen()]),
                page.button(
                    "inst-open-screen",
                    "Open Screen",
                    BtnKind::Primary,
                    vec![page.open_screen(), seen()],
                ),
            ];
            (say("Ready".to_owned(), p.green, p.live), buttons)
        }
    };
    let made_of = [&m.system_label, &m.graphics_summary, &m.graphics_detail]
        .into_iter()
        .filter(|words| !words.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");
    div()
        .w_full()
        .min_h(px(page.cx.room.head()))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(26.0))
                                .line_height(px(31.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(install.title.clone()),
                        )
                        .child(state),
                )
                .when(!made_of.is_empty(), |d| {
                    d.child(div().mt(px(3.0)).truncate().text_color(p.muted).child(made_of))
                }),
        )
        .child(div().flex_shrink_0().flex().items_center().gap(px(8.0)).children(buttons))
}

/// The colours of what is on a screen, which is dark whatever the theme is.
fn dark(p: &Palette) -> Palette {
    let dark = Palette::build(
        ThemeFlavor::Dark,
        AccentColor::Blue,
        BackdropMode::Solid,
        &CustomThemeColors::default(),
        WindowAppearance::Dark,
    );
    Palette { accent: p.accent, on_accent: p.on_accent, ..dark }
}

/// The machine's screen, with what matters now on it. A click opens it where there is something to see.
fn screen(page: &Page) -> Stateful<Div> {
    let p = &dark(page.p);
    let install = page.install;
    let faint = |words: &str| {
        div()
            .w_full()
            .text_size(px(13.0))
            .font_weight(FontWeight::NORMAL)
            .text_color(p.muted)
            .child(words.to_owned())
    };
    let mut on_it = div()
        .w_full()
        .max_w(px(WORDS))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.0))
        .text_center()
        .text_size(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .child(img(icon_tiles::tile(page.m.icon, TILE)).size(px(TILE)));
    let mut click = None;
    match &install.phase {
        InstallProgressPhase::Running => {
            on_it = on_it.children(bar(install, p)).children(step_of(&install.steps));
            click = install.can_watch_screen.then(|| vec![page.open_screen()]);
        }
        InstallProgressPhase::Failed { code, choices } => {
            let buttons = choices.iter().enumerate().map(|(n, (id, label))| {
                let kind = if n == 0 { BtnKind::Primary } else { BtnKind::Secondary };
                let choose = vec![mac_act(MacUiAction::InstallChoice(id.clone()))];
                large_btn(format!("inst-fail-{n}"), label, kind, true, p, page.on(choose))
            });
            on_it = on_it
                .child(install.subtitle.clone())
                .children(code.as_ref().map(|code| faint(&format!("Error {code}"))))
                .child(
                    div()
                        .mt(px(6.0))
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(px(8.0))
                        .children(buttons),
                );
        }
        InstallProgressPhase::Done { .. } => {
            on_it = on_it.child("Click to open its screen");
            click = Some(vec![page.open_screen(), mac_act(MacUiAction::MarkInstallSeen)]);
        }
    }
    // What failed stands over its buttons; the rest is said under what is being done.
    if !matches!(install.phase, InstallProgressPhase::Failed { .. }) {
        on_it = on_it.child(faint(&install.subtitle));
    }
    let accent = page.p.accent;
    let screen = div()
        .id("inst-screen")
        .flex_1()
        .min_w_0()
        .h_full()
        .rounded(px(SCREEN_CORNER))
        .bg(p.main_bg)
        .border_1()
        .border_color(page.p.border)
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .min_h_full()
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(on_it),
        );
    match click {
        Some(actions) => screen
            .role(Role::Button)
            .aria_label(format!("Open the screen of {}", page.m.name))
            .cursor(CursorStyle::PointingHand)
            .hover(move |s| s.border_color(accent))
            .on_click(page.on(actions)),
        None => screen,
    }
}

/// How far a step is, of 1, when the whole installation is `percent` done and `done` of its `steps` are.
fn share_of_active(percent: Option<u8>, done: usize, steps: usize) -> f32 {
    let whole = f32::from(percent.unwrap_or(0)) / 100.0 * steps as f32;
    (whole - done as f32).clamp(0.0, 1.0)
}

/// The installation's bar, a part for each step; with no steps, one for all of it.
fn bar(install: &InstallProgressVm, p: &Palette) -> Option<Div> {
    let part = |share: f32, wide: f32| {
        let filled = (share > 0.0)
            .then(|| div().h_full().w(relative(share)).min_w(px(PART_HEIGHT)).rounded_full().bg(p.text));
        div().w(px(wide)).h(px(PART_HEIGHT)).rounded_full().bg(p.share_host).children(filled)
    };
    if install.steps.is_empty() {
        return install.percent.map(|percent| part(f32::from(percent.min(100)) / 100.0, 5.0 * PART));
    }
    let done = install.steps.iter().filter(|step| step.state == "done").count();
    let active = share_of_active(install.percent, done, install.steps.len());
    Some(div().flex().gap(px(6.0)).children(install.steps.iter().map(|step| {
        let share = match step.state.as_str() {
            "done" => 1.0,
            "active" => active,
            _ => 0.0,
        };
        part(share, PART)
    })))
}

/// Which step is at work, and of how many.
fn step_of(steps: &[InstallStepVm]) -> Option<String> {
    let at = steps.iter().position(|step| step.state == "active")?;
    Some(format!("Step {} of {}", at + 1, steps.len()))
}

/// Beside the screen: the steps, or once the machine is ready, how to sign in.
fn side(page: &Page) -> Option<Div> {
    let card = match &page.install.phase {
        InstallProgressPhase::Done { account, password, test_mode_note } => {
            sign_in(account, password.as_deref().unwrap_or_default(), *test_mode_note, page)?
        }
        phase => {
            let failed = matches!(phase, InstallProgressPhase::Failed { .. });
            steps(if failed { "Steps" } else { "Installing" }, page)?
        }
    };
    Some(div().w(px(page.cx.room.side())).h_full().flex_shrink_0().flex().flex_col().child(card))
}

fn card(title: &str, p: &Palette) -> Div {
    surface(p)
        .w_full()
        .max_h_full()
        .px(px(17.0))
        .pt(px(15.0))
        .pb(px(6.0))
        .flex()
        .flex_col()
        .child(div().flex_shrink_0().mb(px(8.0)).font_weight(FontWeight::SEMIBOLD).child(title.to_owned()))
}

/// Every step with its mark. What the mark doesn't say, such as how far one is, stands under it.
fn steps(title: &str, page: &Page) -> Option<Div> {
    let steps = &page.install.steps;
    let rows = steps.iter().enumerate().map(|(n, step)| step_row(n, step, page.p));
    (!steps.is_empty()).then(|| {
        card(title, page.p).child(
            div().id("inst-steps").w_full().min_h_0().overflow_y_scroll().flex().flex_col().children(rows),
        )
    })
}

fn step_row(n: usize, step: &InstallStepVm, p: &Palette) -> Stateful<Div> {
    let (which, plain) = match step.state.as_str() {
        "done" => (Mark::Done, "Done"),
        "active" => (Mark::Active, ""),
        "failed" => (Mark::Failed, ""),
        _ => (Mark::Waiting, "Waiting"),
    };
    let waits = which == Mark::Waiting;
    let detail = Some(&step.detail).filter(|detail| !detail.is_empty() && detail.as_str() != plain);
    div()
        .id(SharedString::from(format!("inst-step-{n}")))
        .aria_label(format!("{}: {}", step.label, step.detail))
        .w_full()
        .flex_shrink_0()
        .py(px(7.0))
        .flex()
        .items_start()
        .gap(px(11.0))
        .child(mark(which, p))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_color(if waits { p.muted } else { p.text })
                        .when(which == Mark::Active, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .child(step.label.clone()),
                )
                .children(detail.map(|detail| {
                    div()
                        .text_size(px(12.5))
                        .text_color(if which == Mark::Failed { p.red } else { p.muted })
                        .child(detail.clone())
                })),
        )
}

/// The account the installation made, and what is to know of this copy of Windows.
fn sign_in(account: &str, password: &str, test_mode: bool, page: &Page) -> Option<Div> {
    let p = page.p;
    let row = |id: &'static str, title: &str, about: &str, copied: &str| {
        div()
            .w_full()
            .py(px(9.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title.to_owned()))
                    .child(div().text_size(px(12.5)).text_color(p.muted).truncate().child(about.to_owned())),
            )
            .child(clickable_btn(
                id,
                "Copy",
                BtnKind::Secondary,
                true,
                p,
                page.on(vec![UiAction::CopyText(copied.to_owned())]),
            ))
    };
    let mut rows = Vec::new();
    if !account.is_empty() {
        rows.push(row("inst-copy-user", "Account", account, account));
    }
    if !password.is_empty() {
        rows.push(row("inst-copy-pass", "Password", "Stored in your Keychain", password));
    }
    if test_mode {
        rows.push(div().w_full().py(px(9.0)).text_size(px(12.5)).text_color(p.muted).child(TEST_MODE));
    }
    let title = if account.is_empty() && password.is_empty() { "Good to Know" } else { "Sign In" };
    let lines = rows.into_iter().map(|row| row.border_t_1().border_color(p.rule)).collect::<Vec<_>>();
    (!lines.is_empty()).then(|| card(title, p).children(lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(state: &str) -> InstallStepVm {
        InstallStepVm { state: state.to_owned(), ..InstallStepVm::default() }
    }

    #[test]
    fn the_step_at_work_is_counted_from_one() {
        assert_eq!(step_of(&[step("done"), step("active"), step("pending")]).unwrap(), "Step 2 of 3");
        assert_eq!(step_of(&[step("done"), step("failed")]), None);
    }

    #[test]
    fn the_active_part_of_the_bar_is_what_the_done_ones_leave() {
        // Two of four steps are done and the third is halfway: 62.5% of all.
        assert!((share_of_active(Some(62), 2, 4) - 0.48).abs() < 0.001);
        assert_eq!(share_of_active(None, 2, 4), 0.0);
        assert_eq!(share_of_active(Some(100), 2, 4), 1.0);
    }
}
