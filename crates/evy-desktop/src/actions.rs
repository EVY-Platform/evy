//! The app's actions: what its key bindings, menus and buttons dispatch.

gpui::actions!(
    evy,
    [
        ToggleDebugPanel,
        ToggleToolsPanel,
        /// Graceful quit: `Command::Shutdown`, wait for `done` (its key bindings, window close).
        Quit,
        ToggleFullscreen,
        /// Fill the usable area of the current display or restore the previous frame.
        FitScreen,
        NewChat,
    ]
);
