//! What lies over the page, and which part of it is on top. Only that one is drawn, so only it has
//! the keys: what is under it would take them unseen.

use crate::areas::dialogs::DialogsSheet;
use crate::model::AppModel;
use crate::text_input::TextFieldId;

/// The layers of the window, the top one first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layer {
    /// A question, to answer before anything else.
    Question,
    Palette,
    /// The Windows app's New Machine and Send Report.
    NewMachine,
    Report,
    /// The Mac and Linux apps': New Machine with the first run, then About, Send Report and the rest.
    AreaNewMachine,
    AreaDialogs,
    /// The page, or the Activity Log over it, which is the window's own and under every other sheet.
    Page,
}

/// The layer on top.
pub(crate) fn top(model: &AppModel) -> Layer {
    if model.dialog.is_some() {
        Layer::Question
    } else if model.palette.open {
        Layer::Palette
    } else if model.new_machine.open {
        Layer::NewMachine
    } else if model.report.open {
        Layer::Report
    } else if model.areas.new_machine.is_open() {
        Layer::AreaNewMachine
    } else if model.areas.dialogs.open.is_some() {
        Layer::AreaDialogs
    } else {
        Layer::Page
    }
}

/// Whether the host has a sheet or a question open.
pub(crate) fn has_sheet(model: &AppModel) -> bool {
    top(model) != Layer::Page
}

/// Whether the question of `before` is over in `after`: gone, or another one in its place.
pub(crate) fn new_question(before: &AppModel, after: &AppModel) -> bool {
    before.dialog.as_ref().map(|asked| &asked.kind) != after.dialog.as_ref().map(|asked| &asked.kind)
}

/// The layer `field` is on.
pub(crate) fn layer_of(field: TextFieldId) -> Layer {
    match field {
        TextFieldId::PaletteSearch => Layer::Palette,
        TextFieldId::NewMachineName
        | TextFieldId::NewMachineInstaller
        | TextFieldId::NewMachineUser
        | TextFieldId::NewMachineLocation
        | TextFieldId::NewMachineShareFolder => Layer::NewMachine,
        TextFieldId::ReportNote | TextFieldId::ReportContact => Layer::Report,
        TextFieldId::NewMachine(_) => Layer::AreaNewMachine,
        TextFieldId::Dialogs(_) => Layer::AreaDialogs,
        _ => Layer::Page,
    }
}

/// Whether `field` can have the caret: nothing lies over it.
pub(crate) fn can_type_in(model: &AppModel, field: TextFieldId) -> bool {
    let layer = layer_of(field);
    layer == top(model)
        && match layer {
            // The first run and a recipe's text lie over New Machine's form.
            Layer::AreaNewMachine => {
                let area = &model.areas.new_machine;
                area.setup.is_none() && area.viewer.is_none()
            }
            Layer::AreaDialogs => matches!(model.areas.dialogs.open, Some(DialogsSheet::Report(_))),
            _ => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::areas::devices::DevicesField;
    use crate::areas::dialogs::{AboutVm, DialogsField, ReportSheetVm};
    use crate::areas::new_machine::{NewMachineDialogVm, NewMachineField, RecipeViewerVm};
    use crate::areas::storage::StorageField;
    use crate::model::{DialogKind, DialogVm};

    fn question() -> DialogVm {
        DialogVm {
            title: "Delete?".into(),
            body: String::new(),
            confirm_label: "Delete".into(),
            cancel_label: "Cancel".into(),
            destructive: true,
            confirm_enabled: true,
            kind: DialogKind::RestartComputer,
        }
    }

    #[test]
    fn a_page_s_field_is_let_go_of_when_a_sheet_or_a_question_covers_it() {
        let fields = [
            TextFieldId::Storage(StorageField::GrowSize),
            TextFieldId::Devices(DevicesField::Name),
            TextFieldId::SnapshotName,
        ];
        let mut model = AppModel::default();
        assert!(fields.iter().all(|&field| can_type_in(&model, field)));
        model.areas.dialogs.open = Some(DialogsSheet::Report(ReportSheetVm::default()));
        assert!(!fields.iter().any(|&field| can_type_in(&model, field)));
        assert!(can_type_in(&model, TextFieldId::Dialogs(DialogsField::ReportContact)));
        model.areas.dialogs.open = None;
        model.dialog = Some(question());
        assert!(!fields.iter().any(|&field| can_type_in(&model, field)));
    }

    #[test]
    fn a_question_has_the_keys_of_the_palette_and_of_a_sheet_under_it() {
        let mut model = AppModel::default();
        model.new_machine.open = true;
        assert!(can_type_in(&model, TextFieldId::NewMachineName));
        model.palette.open = true;
        assert!(can_type_in(&model, TextFieldId::PaletteSearch));
        assert!(!can_type_in(&model, TextFieldId::NewMachineName));
        model.dialog = Some(question());
        assert!(!can_type_in(&model, TextFieldId::PaletteSearch));
        assert_eq!(top(&model), Layer::Question);
    }

    #[test]
    fn a_question_is_over_when_it_is_gone_or_another_one_is_asked() {
        let asks = |kind: Option<DialogKind>| AppModel {
            dialog: kind.map(|kind| DialogVm { kind, ..question() }),
            ..AppModel::default()
        };
        let force = || Some(DialogKind::ForceStop("one".into()));
        assert!(new_question(&asks(force()), &asks(None)));
        assert!(new_question(&asks(force()), &asks(Some(DialogKind::ForceStop("two".into())))));
        // The same one, whose words have changed.
        let mut later = asks(force());
        later.dialog.as_mut().unwrap().body = "It has run for an hour.".into();
        assert!(!new_question(&asks(force()), &later));
    }

    #[test]
    fn what_lies_over_a_sheet_s_own_form_has_its_keys() {
        let name = TextFieldId::NewMachine(NewMachineField::Name);
        let mut model = AppModel::default();
        model.areas.new_machine.dialog = Some(NewMachineDialogVm {
            kinds: None,
            details: None,
            note: None,
            can_create: true,
            creating: false,
        });
        assert!(can_type_in(&model, name));
        model.areas.new_machine.viewer =
            Some(RecipeViewerVm { title: String::new(), text: String::new(), yes: None });
        assert!(!can_type_in(&model, name));

        let note = TextFieldId::Dialogs(DialogsField::ReportDescription);
        let mut model = AppModel::default();
        model.areas.dialogs.open = Some(DialogsSheet::About(AboutVm::default()));
        assert!(!can_type_in(&model, note));
    }
}
