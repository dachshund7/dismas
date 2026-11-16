// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The editor of a smart playlist made by the user: New Smart Playlist on
// the Playlists page, and Edit… in a smart playlist's menu there. It has a
// name, which renames the smart playlist when it's changed, and a rule in
// the search syntax, `Mode::Rule`, where every problem is an error. Both
// are checked as they're typed, and what's wrong with each shows on a line
// under it, as for the searches (`search::ProblemLine`); Save is off until
// both can be used. An empty rule picks every track. What's saved is the
// rule as `Query::to_text()` prints it, so a rule edited by hand keeps its
// text until it's changed. Closing with a changed rule asks first, as Esc
// would lose it. The window writes the file, see `connect_save()`

use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
};

use adw::{prelude::*, subclass::prelude::*};
use gtk::{CompositeTemplate, glib, glib::clone};

use crate::{
    i18n::i18n,
    playlists::{self, NameError},
    rule_files::{self, SmartRule},
    search::ProblemLine,
    search_query::{Mode, Query},
    utils,
};

// What Save gives the window to write
#[derive(Debug)]
pub(crate) struct Saved {
    // The name the smart playlist had, none for a new one
    pub(crate) old_name: Option<String>,
    // Without the surrounding spaces, and checked with
    // `playlists::check_name()` unless it's the old name
    pub(crate) name: String,
    // The rule to write, none when the rule of a smart playlist edited is
    // as it was, so that its file stays as it is
    pub(crate) rule: Option<SmartRule>,
}

type SaveFn = Box<dyn Fn(&SmartPlaylistDialog, Saved)>;

mod imp {
    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/io/github/dachshund7/Dismas/smart-playlist-dialog.ui")]
    pub(crate) struct SmartPlaylistDialog {
        #[template_child]
        pub(crate) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(crate) cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(crate) save_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(crate) name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(crate) name_problem: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(crate) name_problem_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(crate) rule_help_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(crate) rule_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(crate) rule_problem: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(crate) rule_problem_label: TemplateChild<gtk::Label>,

        // The smart playlist edited, by its name and its rule as its file
        // has them; none for a new one
        pub(crate) edited: RefCell<Option<(String, SmartRule)>>,
        // The text of the rule when the dialog opened, to know whether it
        // was changed
        pub(crate) first_rule: RefCell<String>,
        // Whether the name and the rule typed can be saved
        pub(crate) name_usable: Cell<bool>,
        pub(crate) rule_usable: Cell<bool>,
        pub(crate) name_line: OnceCell<Rc<ProblemLine>>,
        pub(crate) rule_line: OnceCell<Rc<ProblemLine>>,
        pub(crate) save: RefCell<Option<SaveFn>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SmartPlaylistDialog {
        const NAME: &'static str = "DismasSmartPlaylistDialog";
        type Type = super::SmartPlaylistDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SmartPlaylistDialog {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }
    }

    impl WidgetImpl for SmartPlaylistDialog {}

    impl AdwDialogImpl for SmartPlaylistDialog {
        // Closing would lose the changed rule, see `rule_changed()`
        fn close_attempt(&self) {
            self.obj().ask_to_discard();
        }
    }
}

glib::wrapper! {
    pub(crate) struct SmartPlaylistDialog(ObjectSubclass<imp::SmartPlaylistDialog>)
        @extends gtk::Widget, adw::Dialog,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl SmartPlaylistDialog {
    // A new smart playlist, with an empty rule
    pub(crate) fn new_smart_playlist() -> Self {
        let dialog: Self = glib::Object::new();
        dialog.set_title(&i18n("New Smart Playlist"));
        dialog.imp().save_button.set_label(&i18n("C_reate"));
        dialog
    }

    // A smart playlist made by the user, with its name and its rule as
    // its file has them
    pub(crate) fn edit(name: &str, rule: SmartRule) -> Self {
        let dialog: Self = glib::Object::new();
        dialog.set_title(&i18n("Edit Smart Playlist"));
        let imp = dialog.imp();
        imp.save_button.set_label(&i18n("_Save"));
        let text = rule.text().to_string();
        imp.edited.replace(Some((name.to_string(), rule)));
        imp.first_rule.replace(text.clone());
        imp.name_row.set_text(name);
        imp.rule_row.set_text(&text);
        dialog
    }

    // What Save does, once the name and the rule are checked: the window
    // writes the file, and closes the dialog, or tells it why it couldn't
    pub(crate) fn connect_save(&self, save: impl Fn(&Self, Saved) + 'static) {
        self.imp().save.replace(Some(Box::new(save)));
    }

    // Says what went wrong in saving, over the dialog, which stays open so
    // that the rule typed isn't lost
    pub(crate) fn toast(&self, message: &str) {
        self.imp()
            .toast_overlay
            .add_toast(utils::plain_toast(message));
    }

    // The smart playlist edited has the name typed now, though the rule
    // couldn't be saved, so that Save doesn't rename it again
    pub(crate) fn renamed(&self, name: &str) {
        let imp = self.imp();
        if let Some((old_name, _)) = &mut *imp.edited.borrow_mut() {
            *old_name = name.to_string();
        }
        self.name_changed();
    }

    // The name that the file of the smart playlist edited has now, see
    // `renamed()`; none for a new one
    pub(crate) fn edited_name(&self) -> Option<String> {
        let edited = self.imp().edited.borrow();
        edited.as_ref().map(|(name, _)| name.clone())
    }

    // Another file took the name typed after it was checked, so the smart
    // playlist couldn't be made or renamed: it's checked again, which says
    // so
    pub(crate) fn name_taken(&self) {
        self.name_changed();
    }

    // Shows it over `parent`, with the focus on the name
    pub(crate) fn present_over(&self, parent: &impl IsA<gtk::Widget>) {
        self.present(Some(parent));
        self.set_focus(Some(&*self.imp().name_row));
    }

    fn setup(&self) {
        let imp = self.imp();
        imp.rule_help_label.set_label(&rule_help());

        let name_text = imp
            .name_row
            .delegate()
            .unwrap_or_else(|| imp.name_row.get().upcast());
        // A smart playlist can't be saved without one
        name_text.update_property(&[gtk::accessible::Property::Required(true)]);
        let line = ProblemLine::new(
            &*imp.name_row,
            &name_text,
            String::new(),
            clone!(
                #[weak(rename_to = dialog)]
                self,
                move |problem| show_line(
                    &dialog.imp().name_problem,
                    &dialog.imp().name_problem_label,
                    problem
                )
            ),
        );
        let _ = imp.name_line.set(line);

        let rule_text = imp
            .rule_row
            .delegate()
            .unwrap_or_else(|| imp.rule_row.get().upcast());
        let line = ProblemLine::new(
            &*imp.rule_row,
            &rule_text,
            rule_help(),
            clone!(
                #[weak(rename_to = dialog)]
                self,
                move |problem| show_line(
                    &dialog.imp().rule_problem,
                    &dialog.imp().rule_problem_label,
                    problem
                )
            ),
        );
        let _ = imp.rule_line.set(line);

        imp.name_row.connect_changed(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.name_changed()
        ));
        imp.rule_row.connect_changed(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.rule_changed()
        ));
        // Enter goes on from the name to the rule, rather than saving a
        // smart playlist of every track while its rule is still empty, and
        // saves from the rule
        imp.name_row.connect_entry_activated(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                dialog.imp().rule_row.grab_focus();
            }
        ));
        imp.rule_row.connect_entry_activated(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.save()
        ));
        imp.save_button.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.save()
        ));
        imp.cancel_button.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                dialog.close();
            }
        ));

        // A new one starts with no name, and an empty rule, which can be
        // saved; `edit()` sets both
        self.name_changed();
        self.rule_changed();
    }

    // The name typed, without the surrounding spaces, or why it can't be
    // used. The smart playlist edited keeps its own
    fn checked_name(&self) -> Result<String, NameError> {
        let imp = self.imp();
        let text = imp.name_row.text();
        let name = text.trim();
        let own = imp
            .edited
            .borrow()
            .as_ref()
            .is_some_and(|(old_name, _)| old_name == name);
        if own {
            return Ok(name.to_string());
        }
        playlists::check_name(name).map(|()| name.to_string())
    }

    // The rule typed, or what's wrong with it
    fn checked_rule(&self) -> Result<Query, String> {
        let query = Query::parse(&self.imp().rule_row.text(), Mode::Rule);
        match rule_files::problem_of(&query) {
            None => Ok(query),
            Some(problem) => Err(problem),
        }
    }

    fn name_changed(&self) {
        let imp = self.imp();
        let checked = self.checked_name();
        imp.name_usable.set(checked.is_ok());
        if let Some(line) = imp.name_line.get() {
            // An empty name isn't wrong, only not there yet
            let error = checked.as_ref().is_err_and(|e| *e != NameError::Empty);
            line.update(checked.err().as_ref().and_then(NameError::message), error);
        }
        self.update_save();
    }

    fn rule_changed(&self) {
        let imp = self.imp();
        let problem = self.checked_rule().err();
        imp.rule_usable.set(problem.is_none());
        if let Some(line) = imp.rule_line.get() {
            let error = problem.is_some();
            line.update(problem, error);
        }
        // Esc and Cancel ask before they lose a changed rule
        self.set_can_close(*imp.rule_row.text() == *imp.first_rule.borrow());
        self.update_save();
    }

    fn update_save(&self) {
        let imp = self.imp();
        imp.save_button
            .set_sensitive(imp.name_usable.get() && imp.rule_usable.get());
    }

    // Checks the name again, as a file can have taken it since it was
    // typed, and hands the smart playlist to the window to write
    fn save(&self) {
        let imp = self.imp();
        self.name_changed();
        let (Ok(name), Ok(query)) = (self.checked_name(), self.checked_rule()) else {
            return;
        };
        let edited = imp.edited.borrow().clone();
        let changed = *imp.rule_row.text() != *imp.first_rule.borrow();
        let rule = match &edited {
            Some(_) if !changed => Ok(None),
            Some((_, rule)) => rule.with_query(&query).map(Some),
            None => SmartRule::new(&query).map(Some),
        };
        // `checked_rule()` found nothing wrong, which is what these check
        let Ok(rule) = rule else {
            return;
        };
        let saved = Saved {
            old_name: edited.map(|(old_name, _)| old_name),
            name,
            rule,
        };
        if let Some(save) = &*imp.save.borrow() {
            save(self, saved);
        }
    }

    // Closing with a changed rule: asks whether to lose it. Cancel leaves the
    // field that had the focus as it was. The dialog gives the focus back as
    // the question closes, by grabbing it, which selects all of a field's
    // text, and the next key typed would replace the rule just kept
    // (`adw_dialog_set_shadowed()` in libadwaita 1.9)
    fn ask_to_discard(&self) {
        let focus = self.focus();
        let selection = focus
            .as_ref()
            .and_then(|focus| focus.downcast_ref::<gtk::Editable>())
            .map(|editable| {
                editable
                    .selection_bounds()
                    .unwrap_or((editable.position(), editable.position()))
            });
        let alert = adw::AlertDialog::builder()
            .heading(i18n("Discard the Changes?"))
            .body(i18n("The changes to the rule will be lost."))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        alert.add_responses(&[("cancel", &i18n("_Cancel")), ("discard", &i18n("_Discard"))]);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.connect_response(
            None,
            clone!(
                #[weak(rename_to = dialog)]
                self,
                move |_, response| {
                    if response == "discard" {
                        dialog.force_close();
                    } else if let Some(focus) = &focus {
                        match focus.downcast_ref::<gtk::Text>() {
                            Some(text) => text.grab_focus_without_selecting(),
                            None => focus.grab_focus(),
                        };
                        if let (Some(editable), Some((start, end))) =
                            (focus.downcast_ref::<gtk::Editable>(), selection)
                        {
                            editable.select_region(start, end);
                        }
                    }
                }
            ),
        );
        alert.present(Some(self));
    }
}

// What the rule field takes, shown under it and said by screen readers
fn rule_help() -> String {
    i18n(
        "A search of the library, e.g. composer:bach, with sort:, pick:, limit: and by: to choose and order the tracks it finds; an empty rule picks every track",
    )
}

fn show_line(revealer: &gtk::Revealer, label: &gtk::Label, problem: Option<&str>) {
    if let Some(problem) = problem {
        label.set_label(problem);
    }
    revealer.set_reveal_child(problem.is_some());
}
