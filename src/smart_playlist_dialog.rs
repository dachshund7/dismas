// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The editor of a smart playlist made by the user: New Smart Playlist on
// the Playlists page, and Edit… in a smart playlist's menu there. It has a
// name, which renames the smart playlist when it's changed, and a rule in
// the search syntax, `Mode::Rule`, where every problem is an error. Save
// Search as Smart Playlist…, in the album pages' menu, opens it with the
// rule of what the page searches for. The name and the rule are checked as
// they're typed, and what's wrong with each shows on a line under it, as
// for the searches (`search::ProblemLine`); Save is off until both can be
// used. Once typing stops, the rule's line says what it finds instead, see
// `find()`. An empty rule picks every track. What's saved is the rule as
// `Query::to_text()` prints it, so a rule edited by hand keeps its text
// until it's changed. Examples has rules to start from. Closing with
// anything changed since the editor opened asks first, as Esc would lose it.
// A description, if one is given, shows on the smart playlist's row in
// place of its rule. Keep Going makes a rule with `limit:` or `per:`
// endless, see `SmartRule::is_endless()`. The window writes the file, see
// `connect_save()`

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use adw::{prelude::*, subclass::prelude::*};
use gtk::{CompositeTemplate, gio, glib, glib::clone};
use itertools::Itertools;

use crate::{
    i18n::{i18n, i18n_k, ni18n_k},
    library::{self, RuleTracks, SearchSources},
    playlists::{self, NameError},
    rule_files::{self, SmartRule},
    search::ProblemLine,
    search_query::{Mode, Query, Unit},
    utils,
    window::SmartPlaylist,
};

// How long the rule waits once typing stops before what it finds is
// worked out, as its problem waits to show (`search::ProblemLine`)
const FIND_DELAY: Duration = Duration::from_millis(500);

// What Save gives the window to write
#[derive(Debug)]
pub(crate) struct Saved {
    // The name the smart playlist had, none for a new one
    pub(crate) old_name: Option<String>,
    // Without the surrounding spaces, and checked with
    // `playlists::check_name()` unless it's the old name
    pub(crate) name: String,
    // The rule to write, none when the rule and the description of a smart
    // playlist edited are as they were, so that its file stays as it is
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
        #[template_child]
        pub(crate) rule_found: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(crate) found_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(crate) found_names_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(crate) examples_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub(crate) endless_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) description_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(crate) description_help_label: TemplateChild<gtk::Label>,

        // The smart playlist edited, by its name and its rule as its file
        // has them; none for a new one
        pub(crate) edited: RefCell<Option<(String, SmartRule)>>,
        // The rule the editor opened with: the file's, the search's, the
        // built-in smart playlist's for a copy, or an empty one for a new
        // smart playlist, see `rule_typed()`
        pub(crate) opening_rule: RefCell<String>,
        // Whether the name and the rule typed can be saved
        pub(crate) name_usable: Cell<bool>,
        pub(crate) rule_usable: Cell<bool>,
        pub(crate) name_line: OnceCell<Rc<ProblemLine>>,
        pub(crate) rule_line: OnceCell<Rc<ProblemLine>>,
        pub(crate) save: RefCell<Option<SaveFn>>,

        // Where the rule finds its tracks, see `set_library()`
        pub(crate) library: RefCell<(SearchSources, Vec<PathBuf>)>,
        // What the rule finds, see `find()`: the wait once typing stops,
        // the number of the rule typed, which goes up each time it changes
        // and as the editor closes, so that what an older one found is
        // dropped, what stops finding
        // the tracks of a rule while they're found, and whether a rule
        // typed since waits for that to end
        pub(crate) find_wait: RefCell<Option<glib::SourceId>>,
        pub(crate) rule_number: Cell<u64>,
        pub(crate) finding: RefCell<Option<Arc<AtomicBool>>>,
        pub(crate) find_again: Cell<bool>,
        // What screen readers were told it finds last
        pub(crate) announced_found: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SmartPlaylistDialog {
        const NAME: &'static str = "DismasSmartPlaylistDialog";
        type Type = super::SmartPlaylistDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            // A rule picked in Examples, see `examples()`
            klass.install_action(
                "editor.use-example",
                Some(glib::VariantTy::STRING),
                |dialog, _, param| {
                    if let Some(rule) = param.and_then(String::from_variant) {
                        dialog.use_example(&rule);
                    }
                },
            );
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

        // Once the editor closes, what the rule finds isn't shown, and no
        // more is found. A find that's stopped then still comes back to the
        // editor, which it holds until it ends, see `find()`
        fn closed(&self) {
            self.obj().drop_finding();
            self.parent_closed();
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

    // A new smart playlist with a rule to start from, and no name yet: the
    // rule of a search, see `library_view::search_rule()`, or a built-in
    // smart playlist's, see `SmartPlaylist::rule()`
    pub(crate) fn with_rule(rule: &str) -> Self {
        let dialog = Self::new_smart_playlist();
        let imp = dialog.imp();
        // Before the rule is filled in, as filling it in looks at whether
        // it was changed
        imp.opening_rule.replace(rule.to_string());
        imp.rule_row.set_text(rule);
        dialog
    }

    // A smart playlist made by the user, with its name and its rule as
    // its file has them
    pub(crate) fn edit(name: &str, rule: SmartRule) -> Self {
        let dialog: Self = glib::Object::new();
        dialog.set_title(&i18n("Edit Smart Playlist"));
        let imp = dialog.imp();
        imp.save_button.set_label(&i18n("_Save"));
        // Before the fields are filled in, which checks them against these,
        // see `changed()`
        let text = rule.text().to_string();
        let description = rule.description().unwrap_or_default().to_string();
        let endless = rule.is_endless();
        imp.opening_rule.replace(text.clone());
        imp.edited.replace(Some((name.to_string(), rule)));
        imp.description_row.set_text(&description);
        imp.endless_row.set_active(endless);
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

    // Where the rule finds its tracks, see `library::rule_tracks()`: the
    // sources of the music folders, and the folders whose tracks are left
    // out. Set before the dialog shows, so before its first rule is found
    pub(crate) fn set_library(&self, sources: SearchSources, hidden: Vec<PathBuf>) {
        self.imp().library.replace((sources, hidden));
    }

    // Shows it over `parent`, with the focus on the name
    pub(crate) fn present_over(&self, parent: &impl IsA<gtk::Widget>) {
        self.present(Some(parent));
        self.set_focus(Some(&*self.imp().name_row));
    }

    fn setup(&self) {
        let imp = self.imp();
        imp.rule_help_label.set_label(&rule_help());
        let menu = gio::Menu::new();
        for (label, rule) in examples() {
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(Some("editor.use-example"), Some(&rule.to_variant()));
            menu.append_item(&item);
        }
        imp.examples_button.set_menu_model(Some(&menu));

        let name_text = text_of(&imp.name_row);
        utils::keep_field_across_breakpoints(&name_text);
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

        let rule_text = text_of(&imp.rule_row);
        utils::keep_field_across_breakpoints(&rule_text);
        let line = ProblemLine::new(
            &*imp.rule_row,
            &rule_text,
            rule_help(),
            clone!(
                #[weak(rename_to = dialog)]
                self,
                move |problem| {
                    let imp = dialog.imp();
                    show_line(&imp.rule_problem, &imp.rule_problem_label, problem);
                    // In the place of what the rule finds
                    if problem.is_some() {
                        imp.rule_found.set_reveal_child(false);
                    }
                }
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
        let description_text = text_of(&imp.description_row);
        utils::keep_field_across_breakpoints(&description_text);
        let help = i18n("Shown on its row in place of the rule, if you give one");
        imp.description_help_label.set_label(&help);
        description_text.update_property(&[gtk::accessible::Property::Description(&help)]);
        if let Some(text) = description_text.downcast_ref::<gtk::Text>() {
            text.set_max_length(rule_files::MAX_DESCRIPTION_LEN as i32);
        }
        imp.description_row.connect_entry_activated(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.save()
        ));
        imp.description_row.connect_changed(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.update_can_close()
        ));
        imp.endless_row.connect_active_notify(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| dialog.update_can_close()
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
        self.update_can_close();
        self.update_save();
    }

    fn rule_changed(&self) {
        let imp = self.imp();
        let checked = self.checked_rule();
        imp.endless_row.set_sensitive(
            checked
                .as_ref()
                .is_ok_and(|query| query.directives().is_limited()),
        );
        let problem = checked.err();
        imp.rule_usable.set(problem.is_none());
        // What it found goes with the rule it was found for: until the rule
        // typed has its own, see `show_found()`, it's dimmed, and screen
        // readers only have the help
        if let Some(found) = imp.rule_found.child() {
            found.add_css_class("dim-label");
        }
        if let Some(line) = imp.rule_line.get() {
            let error = problem.is_some();
            line.set_description(rule_help());
            line.update(problem, error);
        }
        self.find_later();
        self.update_can_close();
        self.update_save();
    }

    // What the rule typed finds is worked out once typing stops, and what
    // was found before it changed is dropped. A rule with a problem finds
    // nothing, and its problem takes the place of what it finds
    fn find_later(&self) {
        let imp = self.imp();
        self.drop_finding();
        if !imp.rule_usable.get() {
            return;
        }
        let id = glib::timeout_add_local_once(
            FIND_DELAY,
            clone!(
                #[weak(rename_to = dialog)]
                self,
                move || {
                    dialog.imp().find_wait.replace(None);
                    dialog.find();
                }
            ),
        );
        imp.find_wait.replace(Some(id));
    }

    // Finds the tracks of the rule typed in the library, in a separate
    // thread, and says how many there are and how long they last, under the
    // rule, as the smart playlist would pick them now. One rule at a time,
    // as a rule over a large library takes a while: a change of the rule
    // stops finding the tracks of the one before, and the rule typed waits
    // for that to end. What was heard of the track playing isn't saved
    // first, as it is when a smart playlist is shown, so it counts once it
    // ends
    fn find(&self) {
        let imp = self.imp();
        if imp.finding.borrow().is_some() {
            imp.find_again.set(true);
            return;
        }
        let Ok(query) = self.checked_rule() else {
            return;
        };
        let by = query.directives().by;
        let number = imp.rule_number.get();
        let (sources, hidden) = imp.library.borrow().clone();
        let stop = Arc::new(AtomicBool::new(false));
        imp.finding.replace(Some(Arc::clone(&stop)));
        glib::spawn_future_local(clone!(
            #[weak(rename_to = dialog)]
            self,
            async move {
                let found = gio::spawn_blocking(move || {
                    library::rule_tracks(&query, Some(&sources), &hidden, Some(&stop))
                })
                .await
                .ok()
                .flatten();
                let imp = dialog.imp();
                imp.finding.replace(None);
                if imp.rule_number.get() == number {
                    dialog.show_found(by, found.as_ref());
                }
                if imp.find_again.take() {
                    dialog.find();
                }
            }
        ));
    }

    // Drops what the rule typed finds, as it changed or the editor closed:
    // finding its tracks stops, if they're being found, and what's found
    // isn't shown, see `find()`, and nothing is found after it, nor once
    // typing stops
    fn drop_finding(&self) {
        let imp = self.imp();
        imp.rule_number.set(imp.rule_number.get() + 1);
        imp.find_again.set(false);
        if let Some(stop) = &*imp.finding.borrow() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(id) = imp.find_wait.take() {
            id.remove();
        }
    }

    // Says what the rule finds, `None` when the library couldn't be read.
    // Screen readers have it in the rule field's description, and are told
    // it as it changes, as typing stops, but not for the rule the editor
    // opened with, which it's said over as it opens
    fn show_found(&self, by: Unit, found: Option<&RuleTracks>) {
        let imp = self.imp();
        let (text, names) = match found {
            Some(found) => (found_text(by, found), names_text(found)),
            None => (i18n("Unable to read the library"), String::new()),
        };
        imp.found_label.set_label(&text);
        imp.found_names_label.set_label(&names);
        imp.found_names_label.set_visible(!names.is_empty());
        if let Some(found) = imp.rule_found.child() {
            found.remove_css_class("dim-label");
        }
        imp.rule_found.set_reveal_child(true);
        if let Some(line) = imp.rule_line.get() {
            let description = [rule_help(), text.clone(), names]
                .into_iter()
                .filter(|part| !part.is_empty())
                .join("\n");
            line.set_description(description);
        }
        if self.rule_typed() && imp.announced_found.borrow().as_deref() != Some(text.as_str()) {
            text_of(&imp.rule_row).announce(&text, gtk::AccessibleAnnouncementPriority::Low);
            imp.announced_found.replace(Some(text));
        }
    }

    // A rule picked in Examples takes the place of the rule typed, and the
    // rule field takes the focus, with the cursor at its end, to go on from
    // there. GTK keeps a change made here out of the field's Undo, so Ctrl+Z
    // doesn't bring the rule typed back. The menu gives the focus back to
    // its button as it closes, after this, so the field takes it once the
    // menu has gone
    fn use_example(&self, rule: &str) {
        self.imp().rule_row.set_text(rule);
        glib::idle_add_local_once(clone!(
            #[weak(rename_to = dialog)]
            self,
            move || {
                let row = &*dialog.imp().rule_row;
                utils::focus_without_selecting(text_of(row).upcast_ref());
                row.set_position(-1);
            }
        ));
    }

    // Whether the rule was changed since the dialog opened, see
    // `opening_rule`. The rule of the smart playlist edited is its file's,
    // which is written again only when it changed
    fn rule_typed(&self) -> bool {
        let imp = self.imp();
        *imp.rule_row.text() != *imp.opening_rule.borrow()
    }

    // Whether anything was changed since the dialog opened: the rule, the
    // name, the description or Keep Going, which only counts for a rule
    // with a limit, as it's saved. A new smart playlist opens with none of
    // them but its rule; the one edited with its file's, and with the name
    // it was renamed to, see `renamed()`
    fn changed(&self) -> bool {
        let imp = self.imp();
        let edited = imp.edited.borrow();
        let (name, description, endless) = match &*edited {
            Some((name, rule)) => (
                name.as_str(),
                rule.description().unwrap_or_default(),
                rule.is_endless(),
            ),
            None => ("", "", false),
        };
        self.rule_typed()
            || imp.name_row.text().trim() != name
            || imp.description_row.text() != description
            || (imp.endless_row.is_active() && imp.endless_row.is_sensitive()) != endless
    }

    // Esc and Cancel ask before they lose a change, see `ask_to_discard()`
    fn update_can_close(&self) {
        self.set_can_close(!self.changed());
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
        let rule = match &edited {
            // A rule edited by hand keeps its text while it isn't changed
            Some((_, rule)) if !self.rule_typed() => Ok(rule.clone()),
            Some((_, rule)) => rule.with_query(&query),
            None => SmartRule::new(&query),
        };
        // `checked_rule()` found nothing wrong, which is what these check
        let Ok(rule) = rule else {
            return;
        };
        let endless = &imp.endless_row;
        let rule = rule
            .with_description(&imp.description_row.text())
            .with_endless(endless.is_active() && endless.is_sensitive());
        let unchanged = edited.as_ref().is_some_and(|(_, edited)| *edited == rule);
        let rule = (!unchanged).then_some(rule);
        let saved = Saved {
            old_name: edited.map(|(old_name, _)| old_name),
            name,
            rule,
        };
        if let Some(save) = &*imp.save.borrow() {
            save(self, saved);
        }
    }

    // Closing with a change, see `changed()`: asks whether to lose it.
    // Cancel leaves the field that had the focus as it was. The dialog gives
    // the focus back as the question closes, by grabbing it, which selects
    // all of a field's text, and the next key typed would replace the text
    // just kept (`adw_dialog_set_shadowed()` in libadwaita 1.9)
    fn ask_to_discard(&self) {
        let focus = self.focus();
        let selection = focus
            .as_ref()
            .and_then(|focus| focus.downcast_ref::<gtk::Editable>())
            .map(utils::Selection::of);
        let alert = adw::AlertDialog::builder()
            .heading(i18n("Discard the Changes?"))
            .body(i18n("The changes to the smart playlist will be lost."))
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
                        utils::focus_without_selecting(focus);
                        if let (Some(editable), Some(selection)) =
                            (focus.downcast_ref::<gtk::Editable>(), selection)
                        {
                            selection.restore(editable);
                        }
                    }
                }
            ),
        );
        alert.present(Some(self));
    }
}

// The text field inside an entry row, which screen readers and the focus
// go to
fn text_of(row: &adw::EntryRow) -> gtk::Editable {
    row.delegate().unwrap_or_else(|| row.clone().upcast())
}

// The rules Examples has to start from, each with what it picks; the rules
// aren't translated. Two are the built-in smart playlists' own
fn examples() -> Vec<(String, &'static str)> {
    vec![
        (
            SmartPlaylist::RecentlyPlayed.description(),
            SmartPlaylist::RecentlyPlayed.rule(),
        ),
        (
            i18n("Played often, not heard for two months"),
            SmartPlaylist::NotHeardLately.rule(),
        ),
        (
            i18n("Played the most in the last month"),
            "plays@-1m:1.. pick:-plays@-1m limit:50 by:track",
        ),
        (
            i18n("Favorite tracks, the newest first"),
            "is:favorite sort:-favorited by:track",
        ),
        (
            i18n("Albums added in the last month"),
            "added:-1m sort:-added by:whole-album",
        ),
        (i18n("Never played"), "-has:played by:album"),
        (
            i18n("Two hours of the works heard longest ago"),
            "pick:played limit:2h by:whole-work",
        ),
        (
            i18n("A random album"),
            "pick:shuffle limit:1 by:whole-album",
        ),
        (
            i18n("Two hours of works, one for each composer"),
            "pick:shuffle per:composer limit:2h by:whole-work",
        ),
    ]
}

// How many there are of each kind of unit a rule gives: albums, or
// recordings of works and tracks on their own
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Counted {
    Albums(usize),
    Tracks { works: usize, tracks: usize },
}

impl Counted {
    // Of `units`, of which `works` are recordings of works, see
    // `RuleTracks`
    fn of(by: Unit, units: usize, works: usize) -> Self {
        match by {
            Unit::Album | Unit::WholeAlbum => Self::Albums(units),
            Unit::Track => Self::Tracks {
                works: 0,
                tracks: units,
            },
            Unit::Work | Unit::WholeWork => Self::Tracks {
                works,
                tracks: units.saturating_sub(works),
            },
        }
    }

    // Whether it has units of one kind only
    fn of_one_kind(self) -> bool {
        !matches!(self, Self::Tracks { works, tracks } if works > 0 && tracks > 0)
    }

    // E.g. "20 albums", or "3 works and 2 tracks". Each count calls
    // `ni18n_k()` itself, as xgettext only finds the strings given to it
    fn text(self) -> String {
        let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let works = |n: usize| {
            ni18n_k(
                // Translators: `{n}` must be left unmodified; it is
                // expanded to the number of recordings of works a smart
                // playlist's rule finds
                "{n} work",
                "{n} works",
                number(n),
                &[("n", &n.to_string())],
            )
        };
        let tracks = |n: usize| {
            ni18n_k(
                // Translators: `{n}` must be left unmodified; it is
                // expanded to the number of tracks a smart playlist's rule
                // finds
                "{n} track",
                "{n} tracks",
                number(n),
                &[("n", &n.to_string())],
            )
        };
        match self {
            Self::Albums(n) => ni18n_k(
                // Translators: `{n}` must be left unmodified; it is
                // expanded to the number of albums a smart playlist's rule
                // finds
                "{n} album",
                "{n} albums",
                number(n),
                &[("n", &n.to_string())],
            ),
            Self::Tracks {
                works: 0,
                tracks: n,
            } => tracks(n),
            Self::Tracks {
                works: n,
                tracks: 0,
            } => works(n),
            Self::Tracks {
                works: w,
                tracks: t,
            } => i18n_k(
                // Translators: `{works}` and `{tracks}` must be left
                // unmodified; they are expanded to "3 works" and "2 tracks"
                // in "3 works and 2 tracks", what a smart playlist's rule
                // finds: recordings of works, and tracks that aren't part
                // of one
                "{works} and {tracks}",
                &[("works", &works(w)), ("tracks", &tracks(t))],
            ),
        }
    }
}

// What a rule finds, as the editor says it: how many units it gives, out of
// how many it matched when its limit leaves some out, and how long they
// last, e.g. "20 of 143 albums · 21 hours"
fn found_text(by: Unit, found: &RuleTracks) -> String {
    if found.paths.is_empty() {
        return i18n("No tracks found");
    }
    let given = Counted::of(by, found.units, found.works);
    let count = if found.units >= found.matched_units {
        given.text()
    } else {
        let matched = Counted::of(by, found.matched_units, found.matched_works);
        // A number alone, where all are of one kind: the units given are
        // among those matched
        let given = if matched.of_one_kind() {
            found.units.to_string()
        } else {
            given.text()
        };
        i18n_k(
            // Translators: `{given}` and `{found}` must be left unmodified;
            // they are expanded to how many albums, works or tracks a smart
            // playlist's rule gives, and how many it finds before its limit
            // leaves some out: "20" and "143 albums" in "20 of 143 albums",
            // or "3 works and 2 tracks" and "40 works and 100 tracks"
            "{given} of {found}",
            &[("given", &given), ("found", &matched.text())],
        )
    };
    utils::count_and_length(count, found.length)
}

// The names of the first units a rule gives, e.g. "Mass in B minor · Cello
// Suite No. 1 · …", apart by dots, as names can have commas
fn names_text(found: &RuleTracks) -> String {
    let mut names = found
        .names
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .join(" · ");
    if !names.is_empty() && found.units > found.names.len() {
        names.push_str(" · …");
    }
    names
}

// What the rule field takes, shown under it and said by screen readers
fn rule_help() -> String {
    i18n(
        "A search of the library, e.g. composer:bach, with sort:, pick:, per:, limit: and by: to choose and order the tracks it finds; an empty rule picks every track",
    )
}

fn show_line(revealer: &gtk::Revealer, label: &gtk::Label, problem: Option<&str>) {
    if let Some(problem) = problem {
        label.set_label(problem);
    }
    revealer.set_reveal_child(problem.is_some());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_example_is_a_rule_as_it_is_saved() {
        for (label, rule) in examples() {
            assert!(!label.is_empty());
            let query = Query::parse(rule, Mode::Rule);
            assert_eq!(rule_files::problem_of(&query), None, "{rule}");
            assert_eq!(query.to_text(), rule, "{rule}");
        }
    }

    fn found(by: Unit, units: usize, works: usize, matched: (usize, usize)) -> String {
        let tracks = RuleTracks {
            paths: vec![PathBuf::from("/music/a.flac")],
            units,
            works,
            matched_units: matched.0,
            matched_works: matched.1,
            length: 3 * 3600 + 60,
            ..Default::default()
        };
        found_text(by, &tracks)
    }

    #[test]
    fn what_a_rule_finds_is_counted_in_its_units() {
        let length = "3 hours 1 minute";
        assert_eq!(
            found(Unit::WholeAlbum, 20, 0, (143, 0)),
            format!("20 of 143 albums · {length}")
        );
        assert_eq!(
            found(Unit::Album, 1, 0, (1, 0)),
            format!("1 album · {length}")
        );
        assert_eq!(
            found(Unit::Track, 100, 0, (100, 0)),
            format!("100 tracks · {length}")
        );
        // A library without works has its tracks on their own
        assert_eq!(
            found(Unit::Work, 5, 0, (40, 0)),
            format!("5 of 40 tracks · {length}")
        );
        assert_eq!(
            found(Unit::WholeWork, 5, 5, (5, 5)),
            format!("5 works · {length}")
        );
        assert_eq!(
            found(Unit::Work, 5, 3, (5, 3)),
            format!("3 works and 2 tracks · {length}")
        );
        // Where the limit keeps units of one kind out of two, both say theirs
        assert_eq!(
            found(Unit::Work, 5, 5, (140, 40)),
            format!("5 works of 40 works and 100 tracks · {length}")
        );
        assert_eq!(
            found(Unit::Work, 5, 5, (40, 40)),
            format!("5 of 40 works · {length}")
        );
        // Nothing, and no length known
        assert_eq!(
            found_text(Unit::Work, &RuleTracks::default()),
            "No tracks found"
        );
        let unknown = RuleTracks {
            paths: vec![PathBuf::from("/music/a.flac")],
            units: 1,
            matched_units: 1,
            ..Default::default()
        };
        assert_eq!(found_text(Unit::Track, &unknown), "1 track");
    }

    #[test]
    fn the_first_names_end_with_a_mark_when_more_follow() {
        let tracks = |names: &[&str], units| RuleTracks {
            names: names.iter().map(ToString::to_string).collect(),
            units,
            ..Default::default()
        };
        assert_eq!(names_text(&tracks(&["A", "B"], 2)), "A · B");
        assert_eq!(
            names_text(&tracks(&["Suite No. 1, BWV 1007", "B", "C"], 9)),
            "Suite No. 1, BWV 1007 · B · C · …"
        );
        assert_eq!(names_text(&tracks(&[" ", "B"], 2)), "B");
        assert_eq!(names_text(&tracks(&[], 0)), "");
    }
}
