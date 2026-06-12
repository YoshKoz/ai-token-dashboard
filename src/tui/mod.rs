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

    // Initial collection and exchange rate fetch in parallel
    let (initial, eur_rate) =
        tokio::join!(registry.collect_all(&config), exchange_rate::eur_per_usd());

    let (tx, rx) = watch::channel(initial);

    // Background refresh task — also handles manual refresh triggers via force_tx
    let (force_tx, mut force_rx) = tokio::sync::mpsc::channel::<()>(1);

    let registry_bg = Arc::clone(&registry);
    let config_bg = config.clone();
    let tx_bg = tx.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(refresh_secs)) => {}
                _ = force_rx.recv() => {}
            }
            let infos = registry_bg.collect_all(&config_bg).await;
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

    let result = event_loop(&mut terminal, rx, refresh_secs, force_tx, eur_rate).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    mut rx: watch::Receiver<Vec<AppInfo>>,
    refresh_secs: u64,
    force_tx: tokio::sync::mpsc::Sender<()>,
    eur_per_usd: f64,
) -> Result<()> {
    let mut app = App::new(refresh_secs, eur_per_usd);
    app.infos = rx.borrow_and_update().clone();
    app.last_refresh = Utc::now();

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
