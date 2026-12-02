use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use adw::{prelude::*, subclass::prelude::*};
use gtk::glib::{self, Properties, clone};
use tracing::error;

use crate::{
    app::{
        config::{APP_ID, URI_SCHEME},
        discord::Discord,
        downloads::{DownloadManager, DownloadSnapshot},
        ext::ASHPDExt,
        ipc::{
            self,
            event::{IpcEvent, IpcEventDiscord, IpcEventDownloads, IpcEventMpv},
        },
        mpris::Mpris,
        tray::Tray,
        video::Video,
        webview::WebView,
        window::Window,
    },
    spawn_local, utils,
};

const PRELOAD_SCRIPT: &str = include_str!("ipc/preload.js");
const DOWNLOADS_UI_SCRIPT: &str = include_str!("ipc/downloads-ui.js");

#[derive(Default)]
struct DownloadPlaybackState {
    active_task_id: Option<String>,
    pending_task: Option<(String, f64)>,
    latest_position: f64,
}

#[derive(Properties, Default)]
#[properties(wrapper_type = super::Application)]
pub struct Application {
    #[property(get, set)]
    dev_mode: Cell<bool>,
    #[property(get, set)]
    startup_url: RefCell<String>,
    #[property(get, set)]
    decorations: Cell<bool>,
    tray: RefCell<Option<Tray>>,
    mpris: RefCell<Option<Mpris>>,
    window: RefCell<Option<Window>>,
    webview: RefCell<Option<WebView>>,
    deeplink: RefCell<Option<String>>,
}

#[glib::object_subclass]
impl ObjectSubclass for Application {
    const NAME: &'static str = "Application";
    type Type = super::Application;
    type ParentType = adw::Application;
}

#[glib::derived_properties]
impl ObjectImpl for Application {}

impl ApplicationImpl for Application {
    fn startup(&self) {
        self.parent_startup();

        let app = self.obj();
        app.setup_actions();
        app.setup_accels();
        app.setup_css();
    }

    fn activate(&self) {
        self.parent_activate();

        let app = self.obj();

        if let Some(window) = app.active_window() {
            window.present();
            return;
        }

        let tray = Tray::default();
        let video = Video::default();
        let mpris = Mpris::default();
        let discord = Discord::new();

        let settings = gtk::gio::Settings::new(APP_ID);
        let configured_location = settings.string("download-location");
        let configured_concurrency = settings.int("download-concurrency").clamp(1, 8) as usize;
        let configured_location =
            (!configured_location.is_empty()).then(|| PathBuf::from(configured_location.as_str()));
        let state_file = dirs::data_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".local/share"))
            .join("stremio")
            .join("downloads.json");
        let downloads = match DownloadManager::new(state_file.clone(), configured_location) {
            Ok(downloads) => {
                downloads.set_max_concurrent_downloads(configured_concurrency);
                downloads.recover();
                Some(downloads)
            }
            Err(error) => {
                error!(%error, "Persistent downloads could not be initialized");
                match DownloadManager::new(state_file, None) {
                    Ok(downloads) => {
                        downloads.set_max_concurrent_downloads(configured_concurrency);
                        downloads.recover();
                        Some(downloads)
                    }
                    Err(error) => {
                        error!(%error, "Default downloads could not be initialized");
                        None
                    }
                }
            }
        };
        let download_playback = Rc::new(RefCell::new(DownloadPlaybackState::default()));

        let startup_url = self.startup_url.borrow();
        let dev_mode = self.dev_mode.get();

        let webview = WebView::default();
        webview.inject_script(PRELOAD_SCRIPT);
        webview.inject_script(DOWNLOADS_UI_SCRIPT);
        webview.load_uri(&startup_url);
        webview.dev_mode(dev_mode);

        let window = Window::new(&app);
        window.set_property("decorations", self.decorations.get());
        window.set_underlay(&video);
        window.set_overlay(&webview);

        let playback_state = download_playback.clone();
        let downloads_for_load = downloads.clone();
        video.connect_playback_loaded(clone!(
            #[weak]
            video,
            move || {
                let pending = playback_state.borrow_mut().pending_task.take();
                if let Some((task_id, position)) = pending {
                    {
                        let mut playback = playback_state.borrow_mut();
                        playback.active_task_id = Some(task_id.clone());
                        playback.latest_position = position;
                    }
                    if position > 0.0 {
                        video.set_mpv_property("time-pos".into(), serde_json::json!(position));
                    }
                    video.observe_mpv_property("time-pos".into());
                    video.observe_mpv_property("pause".into());
                    if let Some(downloads) = downloads_for_load.as_ref() {
                        downloads.record_playback_position(&task_id, position, false);
                    }
                }
            }
        ));

        let playback_state = download_playback.clone();
        let downloads_for_start = downloads.clone();
        video.connect_playback_started(clone!(
            #[weak]
            mpris,
            #[weak]
            video,
            move || {
                let active_playback = {
                    let mut playback = playback_state.borrow_mut();
                    let task_id = playback.active_task_id.take();
                    let position = playback.latest_position;
                    playback.latest_position = 0.0;
                    task_id.map(|task_id| (task_id, position))
                };
                if let (Some(downloads), Some((task_id, position))) =
                    (downloads_for_start.as_ref(), active_playback)
                {
                    downloads.record_playback_position(&task_id, position, true);
                }
                if playback_state.borrow().pending_task.is_some() {
                    video.observe_mpv_property("time-pos".into());
                    video.observe_mpv_property("pause".into());
                }
                mpris.start();
            }
        ));

        let playback_state = download_playback.clone();
        let downloads_for_end = downloads.clone();
        video.connect_playback_ended(clone!(
            #[weak]
            window,
            #[weak]
            webview,
            #[weak]
            mpris,
            move |reason| {
                mpris.stop();
                window.enable_idling();

                let (task_id, position) = {
                    let mut playback = playback_state.borrow_mut();
                    let task_id = playback.active_task_id.take();
                    let position = if reason == "eof" {
                        0.0
                    } else {
                        playback.latest_position
                    };
                    playback.latest_position = 0.0;
                    (task_id, position)
                };
                if let (Some(downloads), Some(task_id)) = (downloads_for_end.as_ref(), task_id) {
                    downloads.record_playback_position(&task_id, position, true);
                }

                let error = (reason == "error").then(|| "Stream failed to load".to_string());
                let message = ipc::create_response(IpcEvent::Mpv(IpcEventMpv::Ended((
                    reason.to_string(),
                    error,
                ))));
                webview.send(&message);
            }
        ));

        let playback_state = download_playback.clone();
        let downloads_for_position = downloads.clone();
        video.connect_mpv_property_change(clone!(
            #[weak]
            webview,
            move |name, value| {
                match name {
                    "time-pos" => {
                        if let Some(position) = value
                            .as_f64()
                            .filter(|position| position.is_finite() && *position >= 0.0)
                        {
                            let task_id = {
                                let mut playback = playback_state.borrow_mut();
                                playback.latest_position = position;
                                playback.active_task_id.clone()
                            };
                            if let (Some(downloads), Some(task_id)) =
                                (downloads_for_position.as_ref(), task_id)
                            {
                                downloads.record_playback_position(&task_id, position, false);
                            }
                        }
                    }
                    "pause" if value.as_bool() == Some(true) => {
                        let (task_id, position) = {
                            let playback = playback_state.borrow();
                            (playback.active_task_id.clone(), playback.latest_position)
                        };
                        if let (Some(downloads), Some(task_id)) =
                            (downloads_for_position.as_ref(), task_id)
                        {
                            downloads.record_playback_position(&task_id, position, true);
                        }
                    }
                    _ => {}
                }

                let message = ipc::create_response(IpcEvent::Mpv(IpcEventMpv::Change((
                    name.to_string(),
                    value,
                ))));

                webview.send(&message);
            }
        ));

        let deeplink = self.deeplink.clone();
        webview.connect_ipc(clone!(
            #[weak]
            app,
            #[weak]
            window,
            #[weak]
            video,
            #[weak]
            mpris,
            move |webview: WebView, message: &str| {
                if let Ok(event) = ipc::parse_request(message) {
                    match event {
                        IpcEvent::Init => {
                            let message = ipc::create_init_response(downloads.is_some());
                            webview.send(&message);
                            if let Some(downloads) = &downloads {
                                send_download_snapshot(&webview, downloads.snapshot());
                            }
                        }
                        IpcEvent::Ready => {
                            if let Some(ref uri) = *deeplink.borrow() {
                                let message =
                                    ipc::create_response(IpcEvent::OpenMedia(uri.to_string()));
                                webview.send(&message);
                            }
                        }
                        IpcEvent::Fullscreen(state) => {
                            window.set_fullscreen(state);

                            let message = ipc::create_response(IpcEvent::Fullscreen(state));
                            webview.send(&message);
                        }
                        IpcEvent::InterfaceScale(scale) => {
                            webview.set_interface_scale(scale);
                        }
                        IpcEvent::MediaStatus(status) => {
                            mpris.set_status(status);

                            if status {
                                window.enable_idling();
                            } else {
                                window.disable_idling();
                            }
                        }
                        IpcEvent::MediaMetadata((title, artist, artwork)) => {
                            mpris.set_metadata(title, artist, artwork);
                        }
                        IpcEvent::Quit => {
                            app.quit();
                        }
                        IpcEvent::Discord(event) => match event {
                            IpcEventDiscord::Connect => {
                                let connected = discord.connect();
                                let message = ipc::create_response(IpcEvent::Discord(
                                    IpcEventDiscord::Status(connected),
                                ));
                                webview.send(&message);
                            }
                            IpcEventDiscord::Disconnect => discord.disconnect(),
                            IpcEventDiscord::SetActivity((details, state, image)) => {
                                discord.set_activity(details, state, image)
                            }
                            IpcEventDiscord::ClearActivity => discord.clear_activity(),
                            _ => {}
                        },
                        IpcEvent::Mpv(event) => match event {
                            IpcEventMpv::Observe(name) => video.observe_mpv_property(name),
                            IpcEventMpv::Command((name, args)) => {
                                video.send_mpv_command(name, args)
                            }
                            IpcEventMpv::Set((name, value)) => video.set_mpv_property(name, value),
                            _ => {}
                        },
                        IpcEvent::Downloads(event) => {
                            if let Some(downloads) = downloads.as_ref() {
                                match event {
                                    IpcEventDownloads::Add(input) => match downloads.add(input) {
                                        Ok(_) => {
                                            send_download_snapshot(&webview, downloads.snapshot())
                                        }
                                        Err(error) => {
                                            send_download_error(&webview, &format!("{error:#}"))
                                        }
                                    },
                                    IpcEventDownloads::List => {
                                        send_download_snapshot(&webview, downloads.snapshot());
                                    }
                                    IpcEventDownloads::Pause(id) => {
                                        downloads.pause(&id);
                                        send_download_snapshot(&webview, downloads.snapshot());
                                    }
                                    IpcEventDownloads::Resume(id) => {
                                        downloads.resume(&id);
                                        send_download_snapshot(&webview, downloads.snapshot());
                                    }
                                    IpcEventDownloads::Cancel(id)
                                    | IpcEventDownloads::Delete(id) => {
                                        downloads.delete(&id);
                                        send_download_snapshot(&webview, downloads.snapshot());
                                    }
                                    IpcEventDownloads::PlaybackStart(id) => {
                                        if let Some(position) = downloads.playback_position(&id) {
                                            download_playback.borrow_mut().pending_task =
                                                Some((id, position));
                                        } else {
                                            send_download_error(
                                                &webview,
                                                "The completed download is unavailable",
                                            );
                                        }
                                    }
                                    IpcEventDownloads::PlaybackStop(id) => {
                                        let active_playback = {
                                            let mut playback = download_playback.borrow_mut();
                                            let matches_active =
                                                playback.active_task_id.as_deref() == Some(&id);
                                            let matches_pending = playback
                                                .pending_task
                                                .as_ref()
                                                .is_some_and(|(pending_id, _)| pending_id == &id);
                                            if matches_active || matches_pending {
                                                let active_task_id = playback.active_task_id.take();
                                                let position = playback.latest_position;
                                                playback.pending_task = None;
                                                playback.latest_position = 0.0;
                                                active_task_id.map(|task_id| (task_id, position))
                                            } else {
                                                None
                                            }
                                        };
                                        if let Some((task_id, position)) = active_playback {
                                            downloads
                                                .record_playback_position(&task_id, position, true);
                                        }
                                    }
                                    IpcEventDownloads::PickDirectory => {
                                        let chooser = window.imp().choose_directory();
                                        let downloads = downloads.clone();
                                        let webview = webview.clone();
                                        spawn_local!(async move {
                                            if let Some(path) = chooser.await {
                                                match downloads.set_location(&path) {
                                                    Ok(selected_path) => {
                                                        let selected_path =
                                                            selected_path.to_string_lossy();
                                                        let settings =
                                                            gtk::gio::Settings::new(APP_ID);
                                                        if let Err(error) = settings.set_string(
                                                            "download-location",
                                                            &selected_path,
                                                        ) {
                                                            send_download_error(
                                                                &webview,
                                                                &error.to_string(),
                                                            );
                                                        } else {
                                                            send_download_snapshot(
                                                                &webview,
                                                                downloads.snapshot(),
                                                            );
                                                        }
                                                    }
                                                    Err(error) => send_download_error(
                                                        &webview,
                                                        &format!("{error:#}"),
                                                    ),
                                                }
                                            }
                                        });
                                    }
                                    IpcEventDownloads::SetConcurrency(value) => {
                                        let settings = gtk::gio::Settings::new(APP_ID);
                                        match settings.set_int("download-concurrency", value as i32)
                                        {
                                            Ok(()) => {
                                                downloads
                                                    .set_max_concurrent_downloads(value as usize);
                                                send_download_snapshot(
                                                    &webview,
                                                    downloads.snapshot(),
                                                );
                                            }
                                            Err(error) => {
                                                send_download_error(&webview, &error.to_string())
                                            }
                                        }
                                    }
                                }
                            } else {
                                send_download_error(
                                    &webview,
                                    "Downloads are unavailable on this device",
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        ));

        webview.connect_fullscreen(clone!(
            #[weak]
            window,
            move |fullscreen: bool| {
                window.set_fullscreen(fullscreen);
            }
        ));

        webview.connect_open_external(clone!(
            #[weak]
            window,
            move |data| {
                if data.starts_with("application/octet-stream") {
                    spawn_local!(async move {
                        match utils::download_file("playlist.m3u8", data).await {
                            Ok(file_path) => window.open_file(file_path),
                            Err(e) => error!("Failed to download file: {e}"),
                        }
                    });
                } else {
                    window.open_uri(data);
                }
            }
        ));

        window.connect_visibility(clone!(
            #[weak]
            webview,
            #[weak]
            tray,
            move |state| {
                let message = ipc::create_response(IpcEvent::Visibility(state));
                webview.send(&message);

                tray.update(state);
            }
        ));
        tray.connect_show(clone!(
            #[weak]
            window,
            move || {
                window.present();
            }
        ));

        tray.connect_hide(clone!(
            #[weak]
            window,
            move || {
                window.set_visible(false);
            }
        ));

        tray.connect_quit(clone!(
            #[weak]
            app,
            move || {
                app.quit();
            }
        ));

        mpris.connect_paused(clone!(
            #[weak]
            webview,
            move |paused| {
                let message = ipc::create_response(IpcEvent::MediaStatus(paused));
                webview.send(&message);
            }
        ));

        mpris.connect_raise(clone!(
            #[weak]
            window,
            move || {
                window.activate();
            }
        ));

        window.present();

        *self.tray.borrow_mut() = Some(tray);
        *self.mpris.borrow_mut() = Some(mpris);
        *self.window.borrow_mut() = Some(window);
        *self.webview.borrow_mut() = Some(webview);
    }

    fn open(&self, files: &[gtk::gio::File], hint: &str) {
        self.parent_open(files, hint);

        if let Some(file) = files.first() {
            let uri = file.uri().to_string();
            if uri.starts_with(URI_SCHEME) {
                let mut deeplink = self.deeplink.borrow_mut();
                *deeplink = Some(uri.clone());

                if let Some(ref webview) = *self.webview.borrow() {
                    let message = ipc::create_response(IpcEvent::OpenMedia(uri));
                    webview.send(&message);
                }
            }
        }

        self.activate();
    }

    fn shutdown(&self) {
        if let Some(window) = self.window.take() {
            window.destroy();
        }

        self.parent_shutdown();
    }
}

fn send_download_snapshot(webview: &WebView, snapshot: DownloadSnapshot) {
    webview.send(&ipc::create_signal("downloads-updated", snapshot));
}

fn send_download_error(webview: &WebView, message: &str) {
    webview.send(&ipc::create_signal(
        "downloads-error",
        serde_json::json!({ "message": message }),
    ));
}

impl GtkApplicationImpl for Application {}
impl AdwApplicationImpl for Application {}
