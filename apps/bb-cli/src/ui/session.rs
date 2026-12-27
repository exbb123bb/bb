use super::*;
pub(super) struct Terminal;
impl Terminal {
    pub(super) fn enter() -> Result<()> {
        terminal::enable_raw_mode()?;
        execute!(
            io::stdout(),
            terminal::EnterAlternateScreen,
            cursor::Hide,
            event::EnableBracketedPaste,
            event::EnableMouseCapture,
            event::EnableFocusChange
        )?;
        Ok(())
    }
    fn leave() {
        let _ = execute!(
            io::stdout(),
            terminal::EndSynchronizedUpdate,
            event::DisableFocusChange,
            event::DisableMouseCapture,
            event::DisableBracketedPaste,
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        Self::leave();
    }
}
