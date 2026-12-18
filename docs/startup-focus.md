# Native pane startup focus

GTK can briefly move focus from mapped terminal input to the focusable Chat or Block pane root during initial layout. The startup coordinator recognizes that container only when it contains the intended native input widget. It continues waiting for mapped input and two stable focus frames within the existing bounded lifetime.

A pointer press, key press or focus transfer to a separate control retires the startup request. Roots of other panes or windows do not qualify for recovery. Existing input method contexts and window activation behavior remain intact.

The mapped regressions in `scripts/test-gtk-display.sh` cover Chat and Block recovery, explicit pointer cancellation, scope to the same native pane, later control ownership, delayed mapping and cleanup of closed windows. Native IM tests exercise production startup and tab-return focus queues.

Native startup acceptance should launch Forge Chat and Block without clicking the composer. The shared family diagnostic supports `--require-startup-focus` for both modes. Run it separately at scales 1, 1.5 and 2 on an isolated Wayland display. A successful run types a real command, decodes its displayed PTY markers and checks fractional scrolling and reversal.
