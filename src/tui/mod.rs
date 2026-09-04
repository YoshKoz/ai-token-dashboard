use anyhow::Result;
use chrono::{DateTime, Utc};
use crossterm::{
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::{io, sync::Arc, time::Duration};
use tokio::sync::watch;

use crate::adapters::exchange_rate;
use crate::adapters::Registry;
use crate::config::Config;
use crate::model::AppInfo;
use crate::state_cache;

pub mod events;
pub mod ui;
use ui::ColorTheme;

pub struct App {
    pub infos: Vec<AppInfo>,
    pub selected: usize,
    pub last_refresh: DateTime<Utc>,
    pub refresh_seconds: u64,
    pub eur_per_usd: f64,
    pub refreshing: bool,
    pub spinner_frame: usize,
    pub show_help: bool,
    pub theme_index: usize,
}

impl App {
    fn new(refresh_seconds: u64, eur_per_usd: f64) -> Self {
        App {
            infos: vec![],
            selected: 0,
            last_refresh: Utc::now(),
            refresh_seconds,
            eur_per_usd,
            refreshing: false,
            spinner_frame: 0,
            show_help: false,
            theme_index: 0,
        }
    }

    fn select_next(&mut self) {
        if !self.infos.is_empty() {
            self.selected = (self.selected + 1) % self.infos.len();
        }
    }

    fn theme(&self) -> &'static ColorTheme {
        &ColorTheme::ALL[self.theme_index % ColorTheme::ALL.len()]
    }

    fn select_prev(&mut self) {
        if !self.infos.is_empty() {
            self.selected = if self.selected == 0 {
                self.infos.len() - 1
            } else {
                self.selected - 1
            };
        }
    }
}

pub async fn run(config: Config, registry: Arc<Registry>) -> Result<()> {
    let refresh_secs = config.refresh_seconds;

    // Build shell AppInfo list (static metadata only) then restore persisted state
    let mut initial = registry.empty_infos(&config);
    let cached_eur = state_cache::restore(&mut initial);

    // Fetch live EUR rate in background; fall back to cached
    let eur_rate_future = exchange_rate::eur_per_usd();

    let (tx, rx) = watch::channel(initial.clone());
    let (force_tx, mut force_rx) = tokio::sync::mpsc::channel::<()>(1);

    let eur_rate = match tokio::time::timeout(Duration::from_secs(3), eur_rate_future).await {
        Ok(r) => r,
        Err(_) => {
            if cached_eur > 0.0 {
                cached_eur
            } else {
                0.0
            }
        }
    };

    let (eur_tx, eur_rx) = watch::channel(eur_rate);

    // Kick off initial collection immediately in background
    let registry_bg = Arc::clone(&registry);
    let config_bg = config.clone();
    let tx_bg = tx.clone();
    let force_tx_init = force_tx.clone();
    let _ = force_tx_init.try_send(());

    tokio::spawn(async move {
        let mut last = initial;
        loop {
            let should_auto = refresh_secs > 0;
            tokio::select! {
                _ = async {
                    if should_auto {
                        tokio::time::sleep(Duration::from_secs(refresh_secs)).await
                    } else {
                        std::future::pending::<()>().await
                    }
                } => {}
                _ = force_rx.recv() => {}
            }
            let seed = std::mem::take(&mut last);
            let (infos, new_eur) = tokio::join!(
                registry_bg.collect_all(&config_bg, seed, Some(tx_bg.clone())),
                exchange_rate::eur_per_usd()
            );
            let _ = eur_tx.send(new_eur);
            last = infos.clone();
            if tx_bg.send(infos).is_err() {
                break;
            }
        }
    });

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = event_loop(&mut terminal, rx, eur_rx, refresh_secs, force_tx).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    mut rx: watch::Receiver<Vec<AppInfo>>,
    mut eur_rx: watch::Receiver<f64>,
    refresh_secs: u64,
    force_tx: tokio::sync::mpsc::Sender<()>,
) -> Result<()> {
    let eur_per_usd = *eur_rx.borrow_and_update();
    let mut app = App::new(refresh_secs, eur_per_usd);
    app.infos = rx.borrow_and_update().clone();
    app.last_refresh = Utc::now();
    // Initial collect is kicked off before the loop — show it as in-flight
    // instead of a misleading "just refreshed" timestamp.
    app.refreshing = true;

    terminal.draw(|f| ui::render(f, &app))?;

    loop {
        // Poll crossterm with 100ms timeout — non-blocking
        let event = tokio::task::spawn_blocking(|| events::next_event(Duration::from_millis(100)))
            .await??;

        // Pick up data if background task finished a collect
        if rx.has_changed().unwrap_or(false) {
            app.infos = rx.borrow_and_update().clone();
            app.last_refresh = Utc::now();
            app.refreshing = false;
            if eur_rx.has_changed().unwrap_or(false) {
                app.eur_per_usd = *eur_rx.borrow_and_update();
            }
            state_cache::save(&app.infos, app.eur_per_usd);
        }

        match event {
            Some(events::AppEvent::Quit) => break,
            Some(events::AppEvent::ForceRefresh) => {
                // Signal the background task to collect immediately — don't block here
                let _ = force_tx.try_send(());
                app.refreshing = true;
            }
            Some(events::AppEvent::SelectNext) => app.select_next(),
            Some(events::AppEvent::SelectPrev) => app.select_prev(),
            Some(events::AppEvent::ToggleHelp) => app.show_help = !app.show_help,
            Some(events::AppEvent::CycleTheme) => {
                app.theme_index = (app.theme_index + 1) % ColorTheme::ALL.len();
            }
            Some(events::AppEvent::Resize(_, _)) | None => {}
            Some(events::AppEvent::Tick) => {
                if app.refreshing {
                    app.spinner_frame = app.spinner_frame.wrapping_add(1);
                }
            }
        }

        terminal.draw(|f| ui::render(f, &app))?;
    }

    Ok(())
}
