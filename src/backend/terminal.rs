pub mod virtual_terminal;

use std::collections::HashMap;

use std::time::Instant;

use color_eyre::eyre::{Result, eyre};
use tokio::sync::mpsc::UnboundedSender;

use crate::ids::{GuidGenerator, TerminalId};
use crate::backend::terminal::virtual_terminal::{
    TerminalEvent, Termination, VirtualTerminal, finish_all, wait_for_all_terminations,
};
use crate::shell::Environment;
use crate::ipc::protocol::*;
// If a second person inspects the same session, we will not resize and their frontend will adapt

pub struct Terminals {
    guids: GuidGenerator,
    terminals: HashMap<TerminalId, VirtualTerminal>,
    events: UnboundedSender<TerminalEvent>,
}

impl Terminals {
    pub fn new(events: UnboundedSender<TerminalEvent>) -> Self {
        Self {
            guids: GuidGenerator::new(),
            terminals: HashMap::new(),
            events,
        }
    }

    pub fn all_screens(&self) -> Vec<TerminalUpdate> {
        self.terminals
            .keys()
            .filter_map(|&id| self.screen(id))
            .collect()
    }

    /// The live screen of a terminal, or `None` if there is no such terminal.
    pub fn screen(&self, terminal_id: TerminalId) -> Option<TerminalUpdate> {
        self.snapshot(terminal_id, 0, 0)
    }

    /// The screen scrolled `scrollback` lines back, or no data if unchanged since `since`.
    /// `None` if there is no such terminal.
    pub fn snapshot(&self, terminal_id: TerminalId, scrollback: u32, since: u64) -> Option<TerminalUpdate> {
        let snapshot = self
            .get(terminal_id)?
            .snapshot(scrollback as usize, since);
        Some(TerminalUpdate {
            terminal_id,
            data: snapshot.data,
            rows: snapshot.rows,
            cols: snapshot.cols,
            scrollback: snapshot.scrollback.try_into().unwrap_or(u32::MAX),
            alternate_screen: snapshot.alternate_screen,
            generation: snapshot.generation,
        })
    }

    pub fn current_command(&self, terminal_id: TerminalId) -> Option<String> {
        Some(self.get(terminal_id)?.get_current_command())
    }

    pub fn working_dir(&self, terminal_id: TerminalId) -> Option<String> {
        Some(self.get(terminal_id)?.get_current_pwd())
    }

    pub fn resize_all(&mut self, rows: u16, cols: u16) {
        for terminal in self.terminals.values_mut() {
            terminal.set_global_size(rows, cols);
            terminal.recalculate_size();
        }
    }

    pub fn send_input(&mut self, terminal_id: TerminalId, bytes: &[u8]) -> Result<()> {
        self.terminal_mut(terminal_id)?.process_input(bytes);
        Ok(())
    }

    pub fn execute(&mut self, terminal_id: TerminalId, command: String) -> Result<()> {
        self.terminal_mut(terminal_id)?.execute_command(command);
        Ok(())
    }

    /// See `VirtualTerminal::launch`.
    pub fn launch(
        &mut self,
        terminal_id: TerminalId,
        working_dir: &str,
        command: Option<String>,
        tracked: bool,
    ) -> Result<()> {
        self.terminal_mut(terminal_id)?
            .launch(working_dir, command, tracked);
        Ok(())
    }

    pub fn last_user_input(&self, terminal_id: TerminalId) -> Option<Instant> {
        self.terminals.get(&terminal_id)?.last_user_input()
    }

    /// See `VirtualTerminal::last_interrupt`.
    pub fn last_interrupt(&self, terminal_id: TerminalId) -> Option<Instant> {
        self.terminals.get(&terminal_id)?.last_interrupt()
    }

    /// Stops every terminal and waits until all their processes are gone (see
    /// `Termination`). Unlike dropping a terminal, this blocks, so it is safe to exit the
    /// process afterwards.
    pub fn shutdown(&mut self) {
        let terminations = self
            .terminals
            .values_mut()
            .filter_map(VirtualTerminal::begin_termination)
            .collect();
        finish_all(terminations);
        self.terminals.clear();
        // Terminals that were closed earlier may still be stopping.
        wait_for_all_terminations();
    }

    /// Stops a terminal's shell (without blocking). Returns false if there was no such terminal.
    pub fn kill(&mut self, terminal_id: TerminalId) -> bool {
        self.terminals.remove(&terminal_id).is_some()
    }

    /// Starts stopping a terminal's shell and removes the terminal. The caller can wait for
    /// the returned termination with `finish_all`; dropping it finishes it in the background.
    /// `None` if there was no such terminal.
    pub fn terminate(&mut self, terminal_id: TerminalId) -> Option<Termination> {
        self.terminals.remove(&terminal_id)?.begin_termination()
    }

    /// Opens a PTY with a shell in it. Fails if the PTY or the shell cannot be created.
    pub fn create(&mut self, rows: u16, cols: u16) -> Result<TerminalId> {
        self.create_with_env(rows, cols, &Environment::new())
    }

    /// Like `create`, with `env` set in the shell on top of the daemon's own environment.
    pub fn create_with_env(&mut self, rows: u16, cols: u16, env: &Environment) -> Result<TerminalId> {
        let id = TerminalId(self.guids.generate());
        let terminal = VirtualTerminal::with_env(id, rows, cols, self.events.clone(), env)?;
        self.terminals.insert(id, terminal);
        Ok(id)
    }

    pub fn get(&self, terminal_id: TerminalId) -> Option<&VirtualTerminal> {
        self.terminals.get(&terminal_id)
    }

    pub fn get_mut(&mut self, terminal_id: TerminalId) -> Option<&mut VirtualTerminal> {
        self.terminals.get_mut(&terminal_id)
    }

    fn terminal_mut(&mut self, terminal_id: TerminalId) -> Result<&mut VirtualTerminal> {
        self.get_mut(terminal_id)
            .ok_or_else(|| eyre!("Terminal {terminal_id:?} not found"))
    }
}
