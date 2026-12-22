//! The desktop's chooser for a file or a folder, which the host asks for (`model/paths.rs`).

use super::GuesthouseView;
use crate::model::{PathRequest, UiAction};
use gpui::{Context, Window};

/// The window a chooser opens over, where the platform's chooser can be told.
#[cfg(target_os = "linux")]
pub(super) type Parent = crate::file_chooser::Parent;
#[cfg(not(target_os = "linux"))]
pub(super) type Parent = ();

#[cfg(target_os = "linux")]
pub(super) fn parent_of(window: &Window) -> Option<Parent> {
    Parent::of(window)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn parent_of(_window: &Window) -> Option<Parent> {
    None
}

impl GuesthouseView {
    /// Opens the desktop's chooser for `request` over `parent`, and tells the host what was chosen. On
    /// Linux that is the FileChooser portal asked with the request's title and filters, and GPUI's
    /// prompt when no portal answers; elsewhere GPUI's prompt, which has neither.
    pub(super) fn choose_paths(
        &mut self,
        request: PathRequest,
        parent: Option<Parent>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        cx.spawn(async move |this, cx| {
            let id = request.id;
            match crate::file_chooser::ask(parent, request.clone()).await {
                crate::file_chooser::Answer::Chosen(paths) => {
                    let _ = this.update(cx, |view, _| (view.on_action)(UiAction::PathsChosen { id, paths }));
                }
                // GPUI's own prompt asks the same portal: the user is told what is missing instead.
                crate::file_chooser::Answer::Failed(why) => {
                    let _ = this.update(cx, |view, _| (view.on_action)(UiAction::PathsFailed { id, why }));
                }
            }
        })
        .detach();
        #[cfg(not(target_os = "linux"))]
        {
            let _ = parent;
            self.prompt_for_paths(request, cx);
        }
    }

    /// GPUI's own chooser for `request`, and the host told what was chosen: Windows' dialogs.
    #[cfg(not(target_os = "linux"))]
    fn prompt_for_paths(&mut self, request: PathRequest, cx: &mut Context<Self>) {
        use crate::model::PathKind;
        use gpui::{AsyncApp, PathPromptOptions, SharedString, WeakEntity};
        use std::path::PathBuf;
        let id = request.id;
        let answer = move |this: WeakEntity<Self>, cx: &mut AsyncApp, paths: Vec<PathBuf>| {
            let _ = this.update(cx, |view, _| (view.on_action)(UiAction::PathsChosen { id, paths }));
        };
        match request.kind {
            PathKind::Open { folders, multiple, accept } => {
                let chosen = cx.prompt_for_paths(PathPromptOptions {
                    files: !folders,
                    directories: folders,
                    multiple,
                    prompt: accept.map(SharedString::from),
                });
                cx.spawn(async move |this, cx| {
                    let paths = chosen.await.ok().and_then(Result::ok).flatten().unwrap_or_default();
                    answer(this, cx, paths);
                })
                .detach();
            }
            PathKind::Save { folder, name } => {
                let chosen = cx.prompt_for_new_path(&folder, name.as_deref());
                cx.spawn(async move |this, cx| {
                    let path = chosen.await.ok().and_then(Result::ok).flatten();
                    answer(this, cx, path.into_iter().collect());
                })
                .detach();
            }
        }
    }
}
