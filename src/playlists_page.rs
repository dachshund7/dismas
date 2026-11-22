// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The list of playlists, with the queue at the top, and the smart
// playlists, the built-in ones first, then those made by the user.
// Activating one shows its tracks in the pane, through the
// `win.show-playlist`, `win.show-smart-playlist` and
// `win.show-user-smart-playlist` actions, without switching to it or
// playing it; a playlist's menu's Switch To switches, through
// `win.select-playlist`, as the menu of the pane's title does. The radio
// only shows which one is selected. Whether a saved playlist's copy is
// kept in the export folder is a check item of its menu, through an action
// of its row, which `win.keep-playlist-copy` changes. The rows are made
// again when the playlists change, and the focus stays with its row, see
// `refocus()`

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
};

use adw::{prelude::*, subclass::prelude::*};
use gtk::{CompositeTemplate, gdk, gio, glib};

use crate::{
    i18n::{i18n, i18n_k, ni18n_k},
    rule_files::{self, LoadError},
    window::SmartPlaylist,
};

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/io/github/dachshund7/Dismas/playlists-page.ui")]
    pub(crate) struct PlaylistsPage {
        #[template_child]
        pub(crate) menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub(crate) playlists_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(crate) smart_group: TemplateChild<adw::PreferencesGroup>,
        // The action of each saved playlist's row, whose state is whether
        // its copy is kept
        pub(crate) keep_copy_actions: RefCell<HashMap<String, gio::SimpleAction>>,
        // The action of each saved playlist's row that stops it following a
        // smart playlist, on while it does, and the smart playlists the
        // saved playlists follow, by their names, see
        // `set_playlist_followings()`
        pub(crate) stop_following_actions: RefCell<HashMap<String, gio::SimpleAction>>,
        // The same as `keep_copy_actions` for the smart playlists made by
        // the user whose rules don't pick at random
        pub(crate) smart_keep_copy_actions: RefCell<HashMap<String, gio::SimpleAction>>,
        pub(crate) playlist_followings: RefCell<HashMap<String, String>>,
        // The name of the selected playlist, empty for the queue
        pub(crate) selected: RefCell<String>,
        // The rows of the queue and the saved playlists, by their names,
        // empty for the queue
        pub(crate) playlist_rows: RefCell<Vec<(String, adw::ActionRow)>>,
        // Whether the queue is the selected playlist, and the line its row
        // has while it follows a smart playlist, see `set_queue_following()`
        pub(crate) queue_selected: Cell<bool>,
        pub(crate) queue_following: RefCell<Option<String>>,
        // The menu of the Queue's row, and how many new tracks its Add New
        // Tracks adds, see `set_queue_offer()`
        pub(crate) queue_menu: RefCell<Option<gio::Menu>>,
        pub(crate) queue_offer: Cell<Option<usize>>,
        // A playlist renamed since the rows were made, by its name then and
        // now, so that the focus follows its row, see `playlist_renamed()`
        pub(crate) renamed: RefCell<Option<(String, String)>>,
        // The rows of the smart playlists made by the user, after the
        // built-in ones, by their names
        pub(crate) user_smart_rows: RefCell<Vec<(String, adw::ActionRow)>>,
        // The last built-in smart playlist's row, which takes the focus
        // once the last of the user's is deleted, see `refocus()`
        pub(crate) last_builtin_row: OnceCell<adw::ActionRow>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlaylistsPage {
        const NAME: &'static str = "DismasPlaylistsPage";
        type Type = super::PlaylistsPage;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            crate::fit_bin::FitBin::static_type();
            crate::page_switcher::PageSwitcher::static_type();
            Self::bind_template(klass);

            klass.set_layout_manager_type::<gtk::BinLayout>();
            klass.set_css_name("playlistspage");
            klass.set_accessible_role(gtk::AccessibleRole::Group);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PlaylistsPage {
        fn constructed(&self) {
            self.parent_constructed();

            crate::utils::setup_primary_menu_button(&self.menu_button, None, None);
            // The Menu key opens the ⋯ menu of the row with the focus
            crate::utils::setup_menu_key(&*self.playlists_list, open_menu_of);
            crate::utils::setup_menu_key(&*self.smart_group, open_menu_of);
            let rows = SmartPlaylist::ALL.map(|kind| {
                let row = builtin_smart_row(kind);
                self.smart_group.add(&row);
                row
            });
            if let Some(row) = rows.last() {
                let _ = self.last_builtin_row.set(row.clone());
            }
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for PlaylistsPage {}
}

glib::wrapper! {
    pub(crate) struct PlaylistsPage(ObjectSubclass<imp::PlaylistsPage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for PlaylistsPage {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl PlaylistsPage {
    // Shows the queue, then the saved playlists; `selected` is the name
    // of the selected one, empty for the queue, and `kept` those whose
    // copies are kept
    pub(crate) fn set_playlists(&self, names: &[String], selected: &str, kept: &[String]) {
        let imp = self.imp();
        let list = imp.playlists_list.get();
        let mut rows = imp.playlist_rows.borrow_mut();
        let renamed = imp.renamed.take();
        let focused = focused_row(&rows).map(|(name, index)| match renamed {
            Some((old, new)) if old == name => (new, index),
            _ => (name, index),
        });
        rows.clear();
        list.remove_all();
        let mut actions = imp.keep_copy_actions.borrow_mut();
        actions.clear();
        let mut stop_actions = imp.stop_following_actions.borrow_mut();
        stop_actions.clear();
        imp.selected.replace(selected.to_string());
        let followings = imp.playlist_followings.borrow();

        // Radio buttons, since exactly one playlist is selected
        let group = gtk::CheckButton::new();
        let queue_row = playlist_row(&i18n("Queue"), "", selected.is_empty(), &group);
        let queue_button = playlist_menu_button(&i18n("Queue"), "", selected.is_empty());
        let queue_menu = queue_button.menu_model().and_downcast::<gio::Menu>();
        if let Some(menu) = &queue_menu {
            show_queue_offer(menu, imp.queue_offer.get());
        }
        imp.queue_menu.replace(queue_menu);
        queue_row.add_suffix(&queue_button);
        imp.queue_selected.set(selected.is_empty());
        show_following_line(
            &queue_row,
            selected.is_empty(),
            imp.queue_following.borrow().as_deref(),
        );
        list.append(&queue_row);
        rows.push((String::new(), queue_row));
        for name in names {
            let row = playlist_row(name, name, name == selected, &group);
            row.add_suffix(&playlist_menu_button(name, name, name == selected));
            let row_actions = gio::SimpleActionGroup::new();
            row.insert_action_group("playlist", Some(&row_actions));
            actions.insert(
                name.clone(),
                keep_copy_action(&row, &row_actions, name, kept.contains(name)),
            );
            let following = followings.get(name).map(String::as_str);
            stop_actions.insert(
                name.clone(),
                stop_following_action(&row, &row_actions, name, following.is_some()),
            );
            show_following_line(&row, name == selected, following_line(following).as_deref());
            list.append(&row);
            rows.push((name.clone(), row));
        }
        if let Some(focused) = focused {
            refocus(&rows, focused, None);
        }
    }

    // A playlist was renamed: when its row has the focus, the row of its new
    // name takes it once the rows are made again, rather than the one in its
    // place
    pub(crate) fn playlist_renamed(&self, name: &str, new_name: &str) {
        self.imp()
            .renamed
            .replace(Some((name.to_string(), new_name.to_string())));
    }

    // Says on the Queue's row that the queue takes in the new tracks of the
    // smart playlist `name`, or more of its tracks as it ends when it's
    // endless, or that it doesn't, in place, as `set_kept_playlists()`
    // changes the rows
    pub(crate) fn set_queue_following(&self, following: Option<(&str, bool)>) {
        let imp = self.imp();
        let line = following.map(|(name, endless)| {
            if endless {
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a smart playlist, whose rule
                // picks more tracks when the queue is about to end
                i18n_k(
                    "More tracks from “{playlist}” are added as the queue ends",
                    &[("playlist", name)],
                )
            } else {
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a smart playlist, whose rule picks
                // the new tracks of the library that are added to the queue
                i18n_k(
                    "New tracks from “{playlist}” are added",
                    &[("playlist", name)],
                )
            }
        });
        if let Some((_, row)) = imp.playlist_rows.borrow().first() {
            show_following_line(row, imp.queue_selected.get(), line.as_deref());
        }
        imp.queue_following.replace(line);
    }

    // The Queue row's menu has Add New Tracks while `n_tracks` new tracks
    // came in too many at once to add them without asking, and wait to be
    // added; in place, as the rows' menus are changed
    pub(crate) fn set_queue_offer(&self, n_tracks: Option<usize>) {
        let imp = self.imp();
        if imp.queue_offer.replace(n_tracks) == n_tracks {
            return;
        }
        if let Some(menu) = &*imp.queue_menu.borrow() {
            show_queue_offer(menu, n_tracks);
        }
    }

    // Says on the saved playlists' rows which smart playlists they follow,
    // by their names, and has their menus' Stop Adding New Tracks while
    // they do, in place, as `set_kept_playlists()` changes the rows
    pub(crate) fn set_playlist_followings(&self, followings: &HashMap<String, String>) {
        let imp = self.imp();
        if *imp.playlist_followings.borrow() == *followings {
            return;
        }
        imp.playlist_followings.replace(followings.clone());
        let selected = imp.selected.borrow();
        for (name, row) in imp.playlist_rows.borrow().iter().skip(1) {
            let following = followings.get(name).map(String::as_str);
            show_following_line(
                row,
                name == &*selected,
                following_line(following).as_deref(),
            );
            if let Some(action) = imp.stop_following_actions.borrow().get(name) {
                action.set_enabled(following.is_some());
            }
        }
    }

    // The same for the smart playlists made by the user
    pub(crate) fn set_kept_smart_playlists(&self, kept: &[String]) {
        for (name, action) in self.imp().smart_keep_copy_actions.borrow().iter() {
            action.set_state(&kept.contains(name).to_variant());
        }
    }

    // Shows which playlists' copies are kept, in place, without the rows
    // made again, which would take the focus from them
    pub(crate) fn set_kept_playlists(&self, kept: &[String]) {
        for (name, action) in self.imp().keep_copy_actions.borrow().iter() {
            action.set_state(&kept.contains(name).to_variant());
        }
    }

    // Shows the smart playlists made by the user after the built-in ones.
    // The rows are made again only when the rule files are read, as one
    // changed, which is less often than the playlists' rows are
    pub(crate) fn set_user_smart_playlists(&self, listed: &[rule_files::Listed], kept: &[String]) {
        let imp = self.imp();
        let mut rows = imp.user_smart_rows.borrow_mut();
        let focused = focused_row(&rows);
        for (_, row) in rows.drain(..) {
            imp.smart_group.remove(&row);
        }
        let mut actions = imp.smart_keep_copy_actions.borrow_mut();
        actions.clear();
        for listed in listed {
            let row = user_smart_row(listed);
            let keeps = listed
                .rule
                .as_ref()
                .is_ok_and(|rule| rule.problem().is_none() && !rule.picks_at_random());
            if keeps {
                let row_actions = gio::SimpleActionGroup::new();
                row.insert_action_group("playlist", Some(&row_actions));
                let name = &listed.name;
                actions.insert(
                    name.clone(),
                    keep_copy_action(&row, &row_actions, name, kept.contains(name)),
                );
            }
            imp.smart_group.add(&row);
            rows.push((listed.name.clone(), row));
        }
        if let Some(focused) = focused {
            refocus(&rows, focused, imp.last_builtin_row.get());
        }
    }

    // Puts the focus on the row of a smart playlist made by the user, as
    // once the editor saved it
    pub(crate) fn focus_user_smart_playlist(&self, name: &str) {
        if let Some((_, row)) = self
            .imp()
            .user_smart_rows
            .borrow()
            .iter()
            .find(|(row_name, _)| row_name == name)
        {
            row.grab_focus();
        }
    }
}

// The name and the place of the row that has the focus, or that a widget
// with it is in, such as its ⋯ button
fn focused_row(rows: &[(String, adw::ActionRow)]) -> Option<(String, usize)> {
    let focus = rows.first()?.1.root()?.focus()?;
    let index = rows
        .iter()
        .position(|(_, row)| focus == *row.upcast_ref::<gtk::Widget>() || focus.is_ancestor(row))?;
    Some((rows[index].0.clone(), index))
}

// Once the rows are made again, the one that had the focus is gone, and
// the focus with it. It goes to the row of the same name, or else, as
// when its playlist was deleted, to the row that takes its place: the one
// after it, or the one before when it was the last, or `fallback` when
// none is left
fn refocus(
    rows: &[(String, adw::ActionRow)],
    (name, index): (String, usize),
    fallback: Option<&adw::ActionRow>,
) {
    if let Some(row) = rows
        .iter()
        .find(|(row_name, _)| *row_name == name)
        .or_else(|| rows.get(index))
        .or(rows.last())
        .map(|(_, row)| row)
        .or(fallback)
    {
        row.grab_focus();
    }
}

// The row of a built-in smart playlist: what it picks, and a menu to play
// it or, for one with a rule, to start a smart playlist of the user's from
// a copy of the rule, as the built-in ones can't be changed. Most Played
// has none, see `SmartPlaylist::rule()`
fn builtin_smart_row(kind: SmartPlaylist) -> adw::ActionRow {
    let title = kind.title();
    let target = kind.name().to_variant();
    let row = adw::ActionRow::builder()
        .title(&title)
        .subtitle(kind.description())
        .activatable(true)
        .action_name("win.show-smart-playlist")
        .action_target(&target)
        .build();
    let menu = gio::Menu::new();
    menu_item(&menu, &i18n("_Play"), "win.play-smart-playlist", &target);
    menu_item(
        &menu,
        &i18n("Edit a _Copy…"),
        "win.copy-smart-playlist",
        &target,
    );
    row.add_suffix(&menu_button(&title, &menu));
    row
}

// The row of a smart playlist made by the user: its description, or else
// its rule, on one line, and
// a menu to play it, edit it, export it or delete it. One whose rule can't
// be carried out says why, and can only be edited, as when its file was
// changed by hand, or deleted, as when it can't be read
fn user_smart_row(listed: &rule_files::Listed) -> adw::ActionRow {
    let name = listed.name.as_str();
    let (subtitle, usable, editable) = match &listed.rule {
        Ok(rule) => match rule.problem() {
            None => (
                rule.description().unwrap_or(rule.text()).to_string(),
                true,
                true,
            ),
            Some(problem) => (problem, false, true),
        },
        Err(LoadError::Newer) => (i18n("Made by a newer version of Dismas"), false, false),
        Err(LoadError::Unreadable) => (i18n("Unable to read the file"), false, false),
    };
    let row = adw::ActionRow::builder()
        // Names and rules can have characters that mean something in
        // markup, such as `<` in a rule
        .use_markup(false)
        .title(name)
        .subtitle_lines(1)
        .activatable(usable)
        .build();
    // Set once the row is made: while it's made, the notifications wait,
    // and the subtitle's label, which takes `use-markup` from the row by
    // them, would still read it as markup
    row.set_subtitle(&subtitle);
    let target = name.to_variant();
    let menu = gio::Menu::new();
    let item = |label: &str, action: &str| menu_item(&menu, label, action, &target);
    if usable {
        row.set_action_name(Some("win.show-user-smart-playlist"));
        row.set_action_target_value(Some(&target));
        item(&i18n("_Play"), "win.play-user-smart-playlist");
        item(&i18n("Open as a _Search"), "win.search-user-smart-playlist");
    }
    if editable {
        item(&i18n("Ed_it…"), "win.edit-user-smart-playlist");
    }
    if usable {
        item(&i18n("_Export…"), "win.export-user-smart-playlist");
        // Hidden while its row has no such action, see
        // `set_user_smart_playlists()`
        let keep = gio::MenuItem::new(
            Some(&i18n("_Keep a Copy in the Export Folder")),
            Some("playlist.keep-copy"),
        );
        keep.set_attribute_value("hidden-when", Some(&"action-missing".to_variant()));
        menu.append_item(&keep);
    }
    item(&i18n("_Delete…"), "win.delete-user-smart-playlist");
    row.add_suffix(&menu_button(name, &menu));
    row
}

// The Menu key on a row with a ⋯ button opens the button's menu
fn open_menu_of(row: &adw::ActionRow) {
    if let Some(button) = menu_button_in(row.upcast_ref())
        && let Some(model) = button.menu_model()
    {
        open_row_menu(row, &button, &model);
    }
}

// The menu of a row opened with the Menu key: the ⋯ button's menu, over the
// button, but on the row, so that the focus comes back to the row once it
// closes, as from the menus of the other lists; the button's own popover
// would leave it on the button. The popover goes once the item's action ran,
// as it can take the row away (Switch To), see `utils::menu_popover()`
fn open_row_menu(row: &adw::ActionRow, button: &gtk::MenuButton, model: &gio::MenuModel) {
    let bounds = button.compute_bounds(row).map(|bounds| {
        gdk::Rectangle::new(
            bounds.x() as i32,
            bounds.y() as i32,
            bounds.width() as i32,
            bounds.height() as i32,
        )
    });
    crate::utils::menu_popover(model, row, bounds.as_ref()).popup();
}

// The ⋯ button among the suffixes of a row
fn menu_button_in(widget: &gtk::Widget) -> Option<gtk::MenuButton> {
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Ok(button) = widget.clone().downcast::<gtk::MenuButton>() {
            return Some(button);
        }
        if let Some(button) = menu_button_in(&widget) {
            return Some(button);
        }
        child = widget.next_sibling();
    }
    None
}

// The menu of a playlist; `name` is empty for the queue, which can't be
// renamed or deleted, only saved as a playlist, exported, or have its
// missing tracks looked for. One that isn't `selected` can be switched to
fn playlist_menu_button(title: &str, name: &str, selected: bool) -> gtk::MenuButton {
    let target = name.to_variant();
    let menu = gio::Menu::new();
    if !selected {
        let switch = gio::MenuItem::new(Some(&i18n("_Switch To")), None);
        switch.set_action_and_target_value(Some("win.select-playlist"), Some(&target));
        menu.append_item(&switch);
    }
    if name.is_empty() {
        menu.append(Some(&i18n("Save _as Playlist…")), Some("win.save-queue"));
    } else {
        menu_item(&menu, &i18n("_Rename…"), "win.rename-playlist", &target);
    }
    menu_item(&menu, &i18n("_Export…"), "win.export-playlist", &target);
    if !name.is_empty() {
        menu.append(
            Some(&i18n("_Keep a Copy in the Export Folder")),
            Some("playlist.keep-copy"),
        );
    }
    menu_item(
        &menu,
        &i18n("Find _Missing Tracks"),
        "win.find-missing-tracks",
        &target,
    );
    if name.is_empty() {
        // Only there while the queue follows a smart playlist, which the
        // action is on for. The last item, see `show_queue_offer()`
        let stop = gio::MenuItem::new(
            Some(&i18n("Stop Adding _New Tracks")),
            Some("win.stop-adding-new-tracks"),
        );
        stop.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        menu.append_item(&stop);
    } else {
        let stop = gio::MenuItem::new(
            Some(&i18n("Stop Adding _New Tracks")),
            Some("playlist.stop-following"),
        );
        stop.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        menu.append_item(&stop);
        menu_item(&menu, &i18n("_Delete…"), "win.delete-playlist", &target);
    }

    menu_button(title, &menu)
}

// Adds an item that activates `action` with `target`
fn menu_item(menu: &gio::Menu, label: &str, action: &str, target: &glib::Variant) {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(Some(action), Some(target));
    menu.append_item(&item);
}

// The ⋯ button of the row of a playlist or a smart playlist, named after
// it for screen readers
fn menu_button(title: &str, menu: &gio::Menu) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .menu_model(menu)
        .valign(gtk::Align::Center)
        .tooltip_text(i18n("More Options"))
        .css_classes(["flat"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&i18n_k(
        // Translators: `{playlist}` must be left unmodified; it is
        // expanded to the name of a playlist
        "Options for {playlist}",
        &[("playlist", title)],
    ))]);
    button
}

// The check item of a saved playlist's menu, in its row's `actions`, where
// the menus that the ⋯ button and the Menu key open find it. The window
// decides, as it can ask for a folder first, and shows the new state
// through `set_kept_playlists()`
fn keep_copy_action(
    row: &adw::ActionRow,
    actions: &gio::SimpleActionGroup,
    name: &str,
    kept: bool,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful("keep-copy", None, &kept.to_variant());
    action.connect_activate(glib::clone!(
        #[weak]
        row,
        #[strong(rename_to = name)]
        name.to_string(),
        move |action, _| {
            let kept = action
                .state()
                .and_then(|state| state.get::<bool>())
                .unwrap_or(false);
            if let Err(e) = row.activate_action(
                "win.keep-playlist-copy",
                Some(&(name.as_str(), !kept).to_variant()),
            ) {
                log::warn!("Unable to change whether a copy of '{name}' is kept: {e}");
            }
        }
    ));
    actions.add_action(&action);
    action
}

// Stop Adding New Tracks in a saved playlist's menu, in its row's
// `actions`, on while it follows a smart playlist, and hidden while it
// doesn't, see `set_playlist_followings()`
fn stop_following_action(
    row: &adw::ActionRow,
    actions: &gio::SimpleActionGroup,
    name: &str,
    following: bool,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new("stop-following", None);
    action.set_enabled(following);
    action.connect_activate(glib::clone!(
        #[weak]
        row,
        #[strong(rename_to = name)]
        name.to_string(),
        move |_, _| {
            if let Err(e) =
                row.activate_action("win.stop-playlist-following", Some(&name.to_variant()))
            {
                log::warn!("Unable to stop '{name}' following its smart playlist: {e}");
            }
        }
    ));
    actions.add_action(&action);
    action
}

// The line of a saved playlist's row while it follows the smart playlist
// `name`, if it does
fn following_line(name: Option<&str>) -> Option<String> {
    name.map(|name| {
        // Translators: `{playlist}` must be left unmodified; it is
        // expanded to the name of a smart playlist, whose rule picks the
        // new tracks of the library that are added to a playlist
        i18n_k(
            "New tracks from “{playlist}” are added",
            &[("playlist", name)],
        )
    })
}

// The item of the Queue row's menu that adds the new tracks that wait, if
// some do, before Stop Adding New Tracks, the last item
fn show_queue_offer(menu: &gio::Menu, n_tracks: Option<usize>) {
    let action = |i: i32| {
        menu.item_attribute_value(i, "action", Some(glib::VariantTy::STRING))
            .and_then(|action| action.get::<String>())
    };
    if let Some(i) =
        (0..menu.n_items()).find(|&i| action(i).as_deref() == Some("win.add-new-tracks"))
    {
        menu.remove(i);
    }
    if let Some(n_tracks) = n_tracks {
        let label = ni18n_k(
            // Translators: `{n}` must be left unmodified; it is expanded to
            // the number of new tracks of the library that a smart playlist
            // the queue follows picked, too many to add them without asking
            "A_dd One New Track",
            "A_dd {n} New Tracks",
            n_tracks as u32,
            &[("n", &n_tracks.to_string())],
        );
        let item = gio::MenuItem::new(Some(&label), Some("win.add-new-tracks"));
        menu.insert_item((menu.n_items() - 1).max(0), &item);
    }
}

// The line of the row of the queue, or of a saved playlist, while it
// follows a smart playlist, if it does, which the row is described by. The
// row of the selected playlist is described by hand, see `playlist_row()`,
// so the line goes into that
fn show_following_line(row: &adw::ActionRow, selected: bool, line: Option<&str>) {
    row.set_subtitle(line.unwrap_or_default());
    if selected {
        let description = match line {
            // Translators: said by screen readers of the queue, while it's
            // the playlist whose tracks are in the player and it takes in
            // the new tracks of a smart playlist; `{line}` must be left
            // unmodified, it is expanded to the line under its name, such as
            // “New tracks from “Bach” are added”
            Some(line) => i18n_k("Selected. {line}", &[("line", line)]),
            None => i18n("Selected"),
        };
        row.upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Description(&description)]);
    }
}

fn playlist_row(
    title: &str,
    name: &str,
    selected: bool,
    group: &gtk::CheckButton,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        // Names can have characters that mean something in markup
        .use_markup(false)
        .activatable(true)
        .action_name("win.show-playlist")
        .action_target(&name.to_variant())
        .build();

    // Only showing which one is selected: activating the row shows its
    // tracks, so the row isn't checked itself, which would say that it
    // switches; the radio is, and the row's description says so. The
    // description is a label the row is described by, as the row
    // describes itself by its subtitle, which is empty, over a
    // description set on it
    let radio = gtk::CheckButton::builder()
        .group(group)
        .active(selected)
        .can_target(false)
        .can_focus(false)
        .valign(gtk::Align::Center)
        .build();
    radio.update_property(&[gtk::accessible::Property::Label(title)]);
    row.add_prefix(&radio);
    if selected {
        // Translators: said by screen readers of the playlist whose tracks
        // are in the player
        let description = i18n("Selected");
        let widget = row.upcast_ref::<gtk::Widget>();
        widget.reset_relation(gtk::AccessibleRelation::DescribedBy);
        widget.update_property(&[gtk::accessible::Property::Description(&description)]);
    }

    row
}
