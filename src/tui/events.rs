use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum AppEvent {
    Quit,
    ForceRefresh,
    SelectNext,
    SelectPrev,
    ToggleHelp,
    CycleTheme,
    Resize(u16, u16),
    Tick,
}

pub fn handle_key(key: KeyEvent) -> Option<AppEvent> {
    match key.code {
        KeyCode::Char('q') | KeyCode::Char('Q') => Some(AppEvent::Quit),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(AppEvent::Quit),
        KeyCode::Char('r') | KeyCode::Char('R') => Some(AppEvent::ForceRefresh),
        KeyCode::Down | KeyCode::Char('j') => Some(AppEvent::SelectNext),
        KeyCode::Up | KeyCode::Char('k') => Some(AppEvent::SelectPrev),
        KeyCode::Char('?') | KeyCode::Char('h') | KeyCode::Char('H') => Some(AppEvent::ToggleHelp),
        KeyCode::F(1) => Some(AppEvent::CycleTheme),
        KeyCode::Char('t') | KeyCode::Char('T') => Some(AppEvent::CycleTheme),
        _ => None,
    }
}

pub fn next_event(timeout: Duration) -> Result<Option<AppEvent>> {
    if event::poll(timeout)? {
        match event::read()? {
            Event::Key(k) => return Ok(handle_key(k)),
            Event::Resize(w, h) => return Ok(Some(AppEvent::Resize(w, h))),
            _ => {}
        }
    }
    Ok(Some(AppEvent::Tick))
}
