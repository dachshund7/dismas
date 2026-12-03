// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashSet,
    path::{Path, PathBuf},
};

use adw::{prelude::*, subclass::prelude::*};
use glib::clone;
use gtk::{CompositeTemplate, gdk, gio, glib};

use crate::{
    application::Application,
    i18n::{i18n, i18n_k, ni18n_k},
    kept_copies,
    library::{self, MusicFolder},
    utils,
};

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/io/github/dachshund7/Dismas/preferences-dialog.ui")]
    pub(crate) struct PreferencesDialog {
        #[template_child]
        pub(crate) music_folders_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub(crate) add_folder_row: TemplateChild<adw::ButtonRow>,
        #[template_child]
        pub(crate) background_play_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) restore_playlist_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) play_history_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) export_folder_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub(crate) clear_export_folder_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(crate) choose_export_folder_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(crate) absolute_paths_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) recoloring_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) waveform_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) zen_mode_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) header_bars_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(crate) replaygain_preamp_row: TemplateChild<adw::SpinRow>,

        pub(crate) settings: OnceCell<gio::Settings>,
        // The music folders, as `MusicFolder`s; each change is stored right
        // away, and the window reads them again once the dialog is closed
        pub(crate) folders: OnceCell<gio::ListStore>,
        // A folder in the list was added again, e.g. one whose access was
        // taken back and given again, so they're read again all the same
        pub(crate) rescan: Cell<bool>,
        // The changes to the folders still on their way, see `FolderChange`
        pub(crate) folder_changes: super::Pending,
        // The paths of the folders that are missing or empty, which their
        // rows say
        pub(crate) unavailable: RefCell<HashSet<PathBuf>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PreferencesDialog {
        const NAME: &'static str = "DismasPreferencesDialog";
        type Type = super::PreferencesDialog;
        type ParentType = adw::PreferencesDialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();

            // Ctrl+comma opens the dialog, and closes it again: the
            // window's shortcuts don't run while a dialog is open
            klass.add_binding(gdk::Key::comma, gdk::ModifierType::CONTROL_MASK, |dialog| {
                dialog.close();
                glib::Propagation::Stop
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PreferencesDialog {
        fn constructed(&self) {
            self.parent_constructed();

            // What depends on the settings watches them, or reads them when
            // it needs them, so the switches only write them
            let obj = self.obj();
            let settings = obj.settings();
            for (key, row) in [
                ("background-play", &self.background_play_row),
                ("restore-playlist", &self.restore_playlist_row),
                ("keep-play-history", &self.play_history_row),
                ("export-absolute-paths", &self.absolute_paths_row),
                ("enable-recoloring", &self.recoloring_row),
                ("show-waveform", &self.waveform_row),
                ("zen-mode", &self.zen_mode_row),
                ("move-from-header-bars", &self.header_bars_row),
            ] {
                settings.bind(key, &**row, "active").build();
            }
            settings
                .bind("replaygain-preamp", &*self.replaygain_preamp_row, "value")
                .build();
            settings
                .bind("replay-gain", &*self.replaygain_preamp_row, "sensitive")
                .get_only()
                .mapping(|mode, _| Some((mode.str() != Some("off")).to_value()))
                .build();
            utils::keep_field_across_breakpoints(&*self.replaygain_preamp_row);

            obj.setup_folders();
            obj.setup_export_folder();
        }
    }

    impl WidgetImpl for PreferencesDialog {}
    impl AdwDialogImpl for PreferencesDialog {}
    impl PreferencesDialogImpl for PreferencesDialog {}
}

glib::wrapper! {
    pub(crate) struct PreferencesDialog(ObjectSubclass<imp::PreferencesDialog>)
        @extends gtk::Widget, adw::Dialog, adw::PreferencesDialog,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for PreferencesDialog {
    fn default() -> Self {
        glib::Object::new()
    }
}

// Work under way, and what waits for the last of it to end
#[derive(Default)]
pub(crate) struct Pending {
    count: Cell<usize>,
    waiting: RefCell<Vec<Box<dyn FnOnce()>>>,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending")
            .field("count", &self.count.get())
            .field("waiting", &self.waiting.borrow().len())
            .finish()
    }
}

impl Pending {
    fn start(&self) {
        self.count.set(self.count.get() + 1);
    }

    fn end(&self) {
        let count = self.count.get().saturating_sub(1);
        self.count.set(count);
        if count == 0 {
            // Taken first, as one can wait again
            for waiting in self.waiting.take() {
                waiting();
            }
        }
    }

    // Runs `f` once nothing is under way, at once if nothing is
    fn when_done(&self, f: impl FnOnce() + 'static) {
        if self.count.get() == 0 {
            f();
        } else {
            self.waiting.borrow_mut().push(Box::new(f));
        }
    }
}

// A change to the music folders that waits for the user to pick a folder,
// and for the disk to resolve it, until it's stored or given up. The
// dialog can be closed meanwhile, as through the portal or on a mount that
// hangs this can take a while: the window waits for the last change before
// it compares the folders, see `PreferencesDialog::when_folders_settle()`
struct FolderChange(PreferencesDialog);

impl FolderChange {
    fn start(dialog: &PreferencesDialog) -> Self {
        dialog.imp().folder_changes.start();
        FolderChange(dialog.clone())
    }
}

impl Drop for FolderChange {
    fn drop(&mut self) {
        self.0.imp().folder_changes.end();
    }
}

impl PreferencesDialog {
    // Whether the music folders should be read again even if they're the
    // same
    pub(crate) fn rescan_requested(&self) -> bool {
        self.imp().rescan.get()
    }

    // Runs `f` once the changes to the folders under way are stored or
    // given up, see `FolderChange`
    pub(crate) fn when_folders_settle(&self, f: impl FnOnce() + 'static) {
        self.imp().folder_changes.when_done(f);
    }

    fn settings(&self) -> &gio::Settings {
        self.imp().settings.get_or_init(utils::settings_manager)
    }

    fn folders(&self) -> &gio::ListStore {
        self.imp()
            .folders
            .get()
            .expect("The folders are set up at construction")
    }

    fn folder_list(&self) -> Vec<MusicFolder> {
        self.folders()
            .iter::<glib::BoxedAnyObject>()
            .flatten()
            .map(|item| item.borrow::<MusicFolder>().clone())
            .collect()
    }

    fn store_folders(&self) {
        library::store_music_folders(self.settings(), &self.folder_list());
    }

    // The folder the copies of playlists are kept in, and the button that
    // stops keeping them, which forgets the folder
    fn setup_export_folder(&self) {
        let imp = self.imp();
        self.update_export_folder();
        self.settings().connect_changed(
            Some("export-folder"),
            clone!(
                #[weak(rename_to = dialog)]
                self,
                move |_, _| dialog.update_export_folder()
            ),
        );
        imp.choose_export_folder_button.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                glib::spawn_future_local(clone!(
                    #[weak]
                    dialog,
                    async move {
                        let parent = dialog.root().and_downcast::<gtk::Window>();
                        let chosen =
                            kept_copies::choose_export_folder(parent.as_ref(), dialog.settings())
                                .await;
                        if let Err(message) = chosen {
                            dialog.toast(&message);
                        }
                    }
                ));
            }
        ));
        imp.clear_export_folder_button.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                let win = dialog.root().and_downcast::<crate::window::Window>();
                if win.is_some_and(|win| win.let_go_of_all_copies()) {
                    dialog.toast(&i18n("Copies of playlists are no longer kept up to date"));
                }
                // The button goes, so the focus goes to the one next to it
                adw::prelude::AdwDialogExt::set_focus(
                    &dialog,
                    Some(&*dialog.imp().choose_export_folder_button),
                );
            }
        ));
    }

    fn update_export_folder(&self) {
        let imp = self.imp();
        let folder = kept_copies::export_folder(self.settings());
        let subtitle = folder.as_ref().map_or_else(
            || i18n("None chosen"),
            |folder| utils::home_path(folder.shown_path()),
        );
        imp.export_folder_row.set_subtitle(&subtitle);
        imp.clear_export_folder_button.set_visible(folder.is_some());
    }

    fn setup_folders(&self) {
        let imp = self.imp();

        // Rows come and go one at a time, so the others keep the focus
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        for folder in library::music_folders(self.settings()) {
            store.append(&glib::BoxedAnyObject::new(folder));
        }
        let _ = imp.folders.set(store.clone());
        imp.music_folders_group.bind_model(
            Some(&store),
            clone!(
                #[weak(rename_to = dialog)]
                self,
                #[upgrade_or_else]
                || gtk::ListBoxRow::new().upcast(),
                move |item| dialog.folder_row(item)
            ),
        );

        imp.add_folder_row.connect_activated(clone!(
            #[weak(rename_to = dialog)]
            self,
            move |_| {
                glib::spawn_future_local(clone!(
                    #[weak]
                    dialog,
                    async move { dialog.add_folder().await }
                ));
            }
        ));
    }

    fn folder_row(&self, item: &glib::Object) -> gtk::Widget {
        let item = item
            .downcast_ref::<glib::BoxedAnyObject>()
            .expect("The folders are boxed");
        let (title, path) = {
            let folder = item.borrow::<MusicFolder>();
            (folder_name(folder.shown_path()), folder.path.clone())
        };
        // The folders it leaves out are listed when it's expanded, so they
        // don't make the page longer
        let row = adw::ExpanderRow::builder()
            .title(title)
            .use_markup(false)
            .build();

        let remove = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .tooltip_text(i18n("Remove Folder"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        // The last folder stays
        self.folders()
            .bind_property("n-items", &remove, "sensitive")
            .transform_to(|_, n_items: u32| Some(n_items > 1))
            .sync_create()
            .build();
        remove.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            #[weak]
            item,
            move |_| dialog.remove_folder(item.upcast_ref())
        ));
        row.add_suffix(&remove);

        // For the tracks that exported playlists give absolute paths, as
        // a server that mounts the folder, or another device, names it
        let mapped = library::export_mappings(self.settings())
            .remove(&path)
            .unwrap_or_default();
        let mapping = adw::EntryRow::builder()
            .title(i18n("Path in _Exported Playlists"))
            .use_underline(true)
            .show_apply_button(true)
            .text(mapped)
            .build();
        mapping.connect_apply(clone!(
            #[weak(rename_to = dialog)]
            self,
            #[weak]
            item,
            #[weak]
            row,
            move |mapping| dialog.set_export_mapping(&item, &row, mapping)
        ));
        utils::keep_field_across_breakpoints(&mapping);
        row.add_row(&mapping);

        let leave_out = adw::ButtonRow::builder()
            .title(i18n("_Leave Out a Folder…"))
            .start_icon_name("list-add-symbolic")
            .use_underline(true)
            .build();
        leave_out.connect_activated(clone!(
            #[weak(rename_to = dialog)]
            self,
            #[weak]
            item,
            #[weak]
            row,
            move |leave_out| {
                glib::spawn_future_local(clone!(
                    #[weak]
                    dialog,
                    #[weak]
                    item,
                    #[weak]
                    row,
                    #[weak]
                    leave_out,
                    async move { dialog.exclude_folder(&item, &row, &leave_out).await }
                ));
            }
        ));
        self.fill_exclusions(item, &row, &leave_out);
        self.update_folder_subtitle(item, &row);

        // Finding out whether it's there can take a moment, e.g. on a
        // network drive. Its albums are kept, but hidden, until it's back
        glib::spawn_future_local(clone!(
            #[weak(rename_to = dialog)]
            self,
            #[weak]
            item,
            #[weak]
            row,
            async move {
                let checked = path.clone();
                let available = gio::spawn_blocking(move || library::is_available(&checked))
                    .await
                    .unwrap_or(true);
                let unavailable = &dialog.imp().unavailable;
                if available {
                    unavailable.borrow_mut().remove(&path);
                } else {
                    unavailable.borrow_mut().insert(path);
                    row.add_prefix(
                        &gtk::Image::builder()
                            .icon_name("dialog-warning-symbolic")
                            .css_classes(["warning"])
                            .build(),
                    );
                }
                dialog.update_folder_subtitle(&item, &row);
            }
        ));

        row.upcast()
    }

    // The path of a folder's row, whether it's there, and how many folders
    // it leaves out
    fn update_folder_subtitle(&self, item: &glib::BoxedAnyObject, row: &adw::ExpanderRow) {
        let folder = item.borrow::<MusicFolder>();
        let mut lines = vec![utils::home_path(folder.shown_path())];
        if self.imp().unavailable.borrow().contains(&folder.path) {
            lines.push(i18n("Not found or empty; its albums are hidden"));
        }
        if let Some(mapped) = library::export_mappings(self.settings()).get(&folder.path) {
            // Translators: `{path}` must be left unmodified; it is expanded
            // to the path a music folder has in exported playlists, such
            // as /music
            lines.push(i18n_k("{path} in exported playlists", &[("path", mapped)]));
        }
        if !folder.excluded.is_empty() {
            let n = folder.excluded.len() as u32;
            lines.push(ni18n_k(
                // Translators: the `{n}` must be left unmodified
                "{n} folder left out",
                "{n} folders left out",
                n,
                &[("n", &n.to_string())],
            ));
        }
        row.set_subtitle(&lines.join("\n"));
    }

    // Lists the folders a folder leaves out, in its row, in their order,
    // with the button that leaves out another one last
    fn fill_exclusions(
        &self,
        item: &glib::BoxedAnyObject,
        row: &adw::ExpanderRow,
        leave_out: &adw::ButtonRow,
    ) {
        // The path in exported playlists stays first
        let mut child = leave_out.parent().and_then(|list| list.first_child());
        while let Some(widget) = child {
            child = widget.next_sibling();
            if !widget.is::<adw::EntryRow>() {
                row.remove(&widget);
            }
        }
        let excluded = item.borrow::<MusicFolder>().excluded.clone();
        for relative in excluded {
            row.add_row(&self.exclusion_row(item, row, relative));
        }
        row.add_row(leave_out);
    }

    // Stores the path a folder has in exported playlists, or takes it away
    // when it's emptied
    fn set_export_mapping(
        &self,
        item: &glib::BoxedAnyObject,
        row: &adw::ExpanderRow,
        mapping: &adw::EntryRow,
    ) {
        let text = mapping.text();
        let mapped = text.trim();
        if !mapped.is_empty() && !library::is_mapped_path(mapped) {
            mapping.add_css_class("error");
            self.toast(&i18n(
                "The path must start with “/”, or with a drive letter, such as “D:”",
            ));
            return;
        }
        mapping.remove_css_class("error");
        let path = item.borrow::<MusicFolder>().path.clone();
        library::set_export_mapping(self.settings(), &path, mapped);
        self.update_folder_subtitle(item, row);
    }

    fn exclusion_row(
        &self,
        item: &glib::BoxedAnyObject,
        row: &adw::ExpanderRow,
        relative: PathBuf,
    ) -> adw::ActionRow {
        let exclusion = adw::ActionRow::builder()
            .title(relative.to_string_lossy())
            .use_markup(false)
            .build();
        let remove = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .tooltip_text(i18n("Include Again"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        remove.connect_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            #[weak]
            item,
            #[weak]
            row,
            #[weak]
            exclusion,
            move |_| dialog.remove_exclusion(&item, &row, &exclusion, &relative)
        ));
        exclusion.add_suffix(&remove);
        exclusion
    }

    // Puts the focus on Add Folder…, for the button of the album page
    // without albums, so that Enter goes on to pick a folder
    pub(crate) fn focus_add_folder(&self) {
        adw::prelude::AdwDialogExt::set_focus(self, Some(&*self.imp().add_folder_row));
    }

    pub(crate) fn toast(&self, title: &str) {
        self.add_toast(utils::plain_toast(title));
    }

    async fn add_folder(&self) {
        let _change = FolderChange::start(self);
        let file_dialog = gtk::FileDialog::builder()
            .title(i18n("Add Music Folder"))
            .modal(true)
            .initial_folder(&gio::File::for_path(glib::home_dir()))
            .build();
        let parent = self.root().and_downcast::<gtk::Window>();
        let Ok(file) = file_dialog.select_folder_future(parent.as_ref()).await else {
            return;
        };
        // E.g. a network location without a local path
        let Some(path) = file.path() else {
            self.toast(&i18n("Only local folders can be added"));
            return;
        };

        // This blocks, as the files of the document portal can be slow
        let folders = self.folder_list();
        let Ok((folder, key, keys, folders)) = gio::spawn_blocking(move || {
            let folder = library::resolve_folder(&path);
            let key = library::folder_key(&folder);
            let keys: Vec<PathBuf> = folders.iter().map(library::folder_key).collect();
            (folder, key, keys, folders)
        })
        .await
        else {
            return;
        };

        // The list changed meanwhile, which `keys` no longer go with
        let store = self.folders();
        if self.folder_list() != folders {
            return;
        }

        // The same folder again: through the portal, it has a new path if
        // it was made again, and it's back if its access was taken back and
        // given again. Either way, its row and its albums are brought up to
        // date
        let mut folder = folder;
        if let Some(pos) = keys.iter().position(|other| *other == key) {
            let old = store
                .item(pos as u32)
                .and_downcast::<glib::BoxedAnyObject>();
            // It leaves out the same folders as before
            if let Some(old) = &old {
                folder
                    .excluded
                    .clone_from(&old.borrow::<MusicFolder>().excluded);
            }
            let old_path = old
                .as_ref()
                .map(|old| old.borrow::<MusicFolder>().path.clone());
            let same = old.is_some_and(|old| *old.borrow::<MusicFolder>() == folder);
            // At its new path, it keeps its path in exported playlists,
            // before its row is made, which shows it
            if let Some(old_path) = old_path
                && let Some(mapped) = library::export_mappings(self.settings()).get(&old_path)
            {
                library::keep_export_mapping(self.settings(), &folder.path, mapped);
            }
            store.splice(pos as u32, 1, &[glib::BoxedAnyObject::new(folder)]);
            self.store_folders();
            self.imp().rescan.set(true);
            if same {
                self.toast(&i18n("The folder is already included"));
            }
            return;
        }
        if keys.iter().any(|other| key.starts_with(other)) {
            self.toast(&i18n("The folder is already included"));
            return;
        }

        // The folders in it go, as it has their albums, and it leaves out
        // the folders they left out
        for pos in (0..keys.len()).rev() {
            let Ok(inner) = keys[pos].strip_prefix(&key) else {
                continue;
            };
            if let Some(item) = store
                .item(pos as u32)
                .and_downcast::<glib::BoxedAnyObject>()
            {
                let excluded = &item.borrow::<MusicFolder>().excluded;
                folder
                    .excluded
                    .splice(0..0, excluded.iter().map(|other| inner.join(other)));
            }
            store.remove(pos as u32);
        }
        store.append(&glib::BoxedAnyObject::new(folder));
        self.store_folders();
    }

    async fn exclude_folder(
        &self,
        item: &glib::BoxedAnyObject,
        row: &adw::ExpanderRow,
        leave_out: &adw::ButtonRow,
    ) {
        let _change = FolderChange::start(self);
        let folder = item.borrow::<MusicFolder>().clone();
        let file_dialog = gtk::FileDialog::builder()
            .title(i18n("Leave Out a Folder"))
            .modal(true)
            .initial_folder(&gio::File::for_path(&folder.path))
            .build();
        let parent = self.root().and_downcast::<gtk::Window>();
        let Ok(file) = file_dialog.select_folder_future(parent.as_ref()).await else {
            return;
        };

        // This blocks, as the files of the document portal can be slow
        let name = folder_name(folder.shown_path());
        let relative = match file.path() {
            Some(path) => gio::spawn_blocking(move || {
                library::relative_to(&library::resolve_folder(&path), &folder)
            })
            .await
            .ok()
            .flatten(),
            None => None,
        };
        let Some(relative) = relative else {
            self.toast(&i18n_k(
                // Translators: the `{folder}` must be left unmodified; it's
                // the name of a music folder
                "Only folders in “{folder}” can be left out",
                &[("folder", &name)],
            ));
            return;
        };
        // It might have been removed in the meantime
        if self.folders().find(item).is_none() {
            return;
        }

        {
            let mut folder = item.borrow_mut::<MusicFolder>();
            if folder
                .excluded
                .iter()
                .any(|other| relative.starts_with(other))
            {
                drop(folder);
                self.toast(&i18n("The folder is already left out"));
                return;
            }
            library::leave_out_as(&mut folder, Path::new(""), &[relative]);
        }
        self.fill_exclusions(item, row, leave_out);
        self.update_folder_subtitle(item, row);
        leave_out.grab_focus();
        self.store_folders();
    }

    fn remove_exclusion(
        &self,
        item: &glib::BoxedAnyObject,
        row: &adw::ExpanderRow,
        exclusion: &adw::ActionRow,
        relative: &Path,
    ) {
        item.borrow_mut::<MusicFolder>()
            .excluded
            .retain(|other| other != relative);
        // Its row is gone with the focus, which goes to the row after it,
        // the button that leaves out another folder if it was the last
        let next = exclusion.next_sibling();
        row.remove(exclusion);
        if let Some(next) = next {
            next.grab_focus();
        }
        self.update_folder_subtitle(item, row);
        self.store_folders();
    }

    // The name of the selected playlist, empty for the queue, if it has
    // tracks of a folder
    fn selected_playlist_with_tracks_in(&self, folder: &Path) -> Option<String> {
        let app = gio::Application::default().and_downcast::<Application>()?;
        let has_tracks = app
            .player()
            .queue()
            .files()
            .iter()
            .filter_map(gio::prelude::FileExt::path)
            .any(|path| path.starts_with(folder));
        has_tracks.then(|| app.playlists().selected())
    }

    fn remove_folder(&self, item: &glib::Object) {
        let imp = self.imp();
        let store = self.folders();
        let Some(pos) = store.find(item) else {
            return;
        };
        let Some(item) = item.downcast_ref::<glib::BoxedAnyObject>() else {
            return;
        };
        let (name, path) = {
            let folder = item.borrow::<MusicFolder>();
            (folder_name(folder.shown_path()), folder.path.clone())
        };
        // Giving another folder a path in exported playlists drops this
        // one's, which its Undo gives back
        let mapped = library::export_mappings(self.settings())
            .get(&path)
            .cloned();
        store.remove(pos);
        self.store_folders();

        // Its row is gone with the focus, which goes to the row that took
        // its place
        let next = pos.min(store.n_items().saturating_sub(1));
        match imp.music_folders_group.row(next) {
            Some(row) => row.grab_focus(),
            None => imp.add_folder_row.grab_focus(),
        };

        // The folders only make up the album grid: the queue and the
        // playlists are lists of files, which play as long as they're there,
        // so the toast says so when the selected one has tracks of the
        // folder. Reading it again, once it's left the library, would take a
        // while, so there's an Undo
        let message = match self.selected_playlist_with_tracks_in(&path) {
            None => i18n_k(
                // Translators: the `{folder}` must be left unmodified; it's
                // the name of a music folder
                "Removed “{folder}”",
                &[("folder", &name)],
            ),
            Some(playlist) if playlist.is_empty() => i18n_k(
                // Translators: the `{folder}` must be left unmodified; it's
                // the name of a music folder
                "Removed “{folder}” from the album grid; the queue keeps its tracks",
                &[("folder", &name)],
            ),
            Some(playlist) => i18n_k(
                // Translators: the `{folder}` and `{playlist}` must be left
                // unmodified; they're the names of a music folder and of a
                // playlist
                "Removed “{folder}” from the album grid; “{playlist}” keeps its tracks",
                &[
                    ("folder", &name),
                    ("playlist", &utils::short_playlist_name(&playlist)),
                ],
            ),
        };
        let toast = utils::plain_toast(&message);
        toast.set_button_label(Some(&i18n("Undo")));
        toast.connect_button_clicked(clone!(
            #[weak(rename_to = dialog)]
            self,
            #[strong]
            item,
            move |_| {
                glib::spawn_future_local(clone!(
                    #[weak]
                    dialog,
                    #[strong]
                    item,
                    #[strong]
                    mapped,
                    async move { dialog.put_back_folder(&item, pos, mapped).await }
                ));
            }
        ));
        self.add_toast(toast);
    }

    // Puts back a folder that was removed, as if it never had been, after
    // the changes made since: with the folders it left out, and its path in
    // exported playlists. If it's listed again, or in a folder added since,
    // it leaves them out of that one; it takes the place of the folders
    // added since inside it, as Add Folder… does
    async fn put_back_folder(&self, item: &glib::BoxedAnyObject, pos: u32, mapped: Option<String>) {
        let _change = FolderChange::start(self);
        let store = self.folders();
        if store.find(item).is_some() {
            return;
        }
        // This blocks, as the files of the document portal can be slow
        let folder = item.borrow::<MusicFolder>().clone();
        let folders = self.folder_list();
        let Ok((key, keys, folders)) = gio::spawn_blocking(move || {
            let keys: Vec<PathBuf> = folders.iter().map(library::folder_key).collect();
            (library::folder_key(&folder), keys, folders)
        })
        .await
        else {
            return;
        };
        // The list changed meanwhile, which `keys` no longer go with
        if self.folder_list() != folders || store.find(item).is_some() {
            return;
        }

        let place = put_back_place(&keys, &key);
        // Its path in exported playlists is kept before its row is made,
        // which shows it: that of the folder it's put back as, or into
        let listed = match &place {
            PutBack::Into(at, inner) => {
                let Some(listed) = store
                    .item(*at as u32)
                    .and_downcast::<glib::BoxedAnyObject>()
                else {
                    return;
                };
                let path = listed.borrow::<MusicFolder>().path.clone();
                Some((listed, inner.as_os_str().is_empty().then_some(path)))
            }
            PutBack::Over(_) => None,
        };
        let mapped_path = match &listed {
            Some((_, path)) => path.clone(),
            None => Some(item.borrow::<MusicFolder>().path.clone()),
        };
        if let Some(path) = mapped_path
            && let Some(mapped) = mapped
        {
            library::keep_export_mapping(self.settings(), &path, &mapped);
        }

        match place {
            PutBack::Into(at, inner) => {
                let Some((listed, _)) = listed else {
                    return;
                };
                let excluded = item.borrow::<MusicFolder>().excluded.clone();
                library::leave_out_as(&mut listed.borrow_mut::<MusicFolder>(), &inner, &excluded);
                // Its row shows what it leaves out
                store.splice(at as u32, 1, std::slice::from_ref(&listed));
            }
            PutBack::Over(inside) => {
                let mut pos = pos;
                for (at, inner) in inside.into_iter().rev() {
                    if let Some(listed) =
                        store.item(at as u32).and_downcast::<glib::BoxedAnyObject>()
                    {
                        let excluded = listed.borrow::<MusicFolder>().excluded.clone();
                        library::leave_out_as(
                            &mut item.borrow_mut::<MusicFolder>(),
                            &inner,
                            &excluded,
                        );
                    }
                    store.remove(at as u32);
                    if (at as u32) < pos {
                        pos -= 1;
                    }
                }
                store.insert(pos.min(store.n_items()), item);
            }
        }
        self.store_folders();
    }
}

// Where a removed folder goes back among the folders listed, as if it had
// never been removed, by the keys of the folders, see `library::folder_key()`
#[derive(Debug, PartialEq)]
enum PutBack {
    // Into the folder listed at a position, which it's in, at a path in
    // that one, or which it is, at an empty path, as Add Folder… finds
    // a folder that's listed already
    Into(usize, PathBuf),
    // Back in the list, in place of the folders listed at these positions,
    // which are in it, at these paths in it
    Over(Vec<(usize, PathBuf)>),
}

fn put_back_place(keys: &[PathBuf], key: &Path) -> PutBack {
    let inner = |outer: &Path, inner: &Path| inner.strip_prefix(outer).ok().map(Path::to_path_buf);
    if let Some((at, path)) = keys
        .iter()
        .enumerate()
        .find_map(|(at, listed)| Some((at, inner(listed, key)?)))
    {
        return PutBack::Into(at, path);
    }
    PutBack::Over(
        keys.iter()
            .enumerate()
            .filter_map(|(at, listed)| Some((at, inner(key, listed)?)))
            .collect(),
    )
}

// The name of a folder, to show
fn folder_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
        .into_owned()
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        path::{Path, PathBuf},
        rc::Rc,
    };

    use super::{Pending, PutBack, put_back_place};
    use crate::library::{self, MusicFolder};

    fn paths(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    // A folder removed, then a change, then the removal's Undo: the
    // folders are as if the removal hadn't happened, then the change had
    #[test]
    fn a_folder_put_back_is_never_listed_twice_or_nested() {
        let classical = Path::new("/m/Music/Classical");
        // Its parent added since: it leaves out what the folder put back
        // left out
        let keys = paths(&["/m/Other", "/m/Music"]);
        assert_eq!(
            put_back_place(&keys, classical),
            PutBack::Into(1, PathBuf::from("Classical"))
        );
        let mut music = MusicFolder::new("/m/Music".into());
        library::leave_out_as(&mut music, Path::new("Classical"), &paths(&["Opera"]));
        assert_eq!(music.excluded, paths(&["Classical/Opera"]));
        assert!(
            music
                .excluded_paths()
                .any(|path| path == classical.join("Opera"))
        );

        // The same folder added again
        let keys = paths(&["/m/Other", "/m/Music/Classical"]);
        assert_eq!(
            put_back_place(&keys, classical),
            PutBack::Into(1, PathBuf::new())
        );

        // Folders in it added since go, and it leaves out what they left
        // out, as Add Folder… does
        let keys = paths(&[
            "/m/Music/Classical/Opera",
            "/m/Other",
            "/m/Music/Classical/Lieder",
        ]);
        assert_eq!(
            put_back_place(&keys, Path::new("/m/Music")),
            PutBack::Over(vec![
                (0, PathBuf::from("Classical/Opera")),
                (2, PathBuf::from("Classical/Lieder")),
            ])
        );

        // Nothing to do with it
        assert_eq!(
            put_back_place(&paths(&["/m/Other", "/m/Musicals"]), Path::new("/m/Music")),
            PutBack::Over(Vec::new())
        );
    }

    // What's left out of a folder already, and what's in that, stays as it
    // is; what's left out inside a folder now left out goes
    #[test]
    fn leaving_out_again_keeps_the_outermost() {
        let mut music = MusicFolder::new("/m/Music".into());
        music.excluded = paths(&["Classical", "Jazz/Live/1999"]);
        library::leave_out_as(
            &mut music,
            Path::new(""),
            &paths(&["Classical/Opera", "Jazz/Live", "Podcasts"]),
        );
        assert_eq!(
            music.excluded,
            paths(&["Classical", "Jazz/Live", "Podcasts"])
        );
    }

    // The window compares the folders once the last change to them ends,
    // or at once with none under way
    #[test]
    fn what_waits_runs_once_the_last_change_ends() {
        let pending = Pending::default();
        let ran = Rc::new(Cell::new(0));
        let count = |ran: &Rc<Cell<i32>>| {
            let ran = ran.clone();
            move || ran.set(ran.get() + 1)
        };
        pending.when_done(count(&ran));
        assert_eq!(ran.get(), 1);

        pending.start();
        pending.start();
        pending.when_done(count(&ran));
        pending.end();
        assert_eq!(ran.get(), 1, "a change is still under way");
        pending.end();
        assert_eq!(ran.get(), 2);
        // Once
        pending.start();
        pending.end();
        assert_eq!(ran.get(), 2);
    }
}
