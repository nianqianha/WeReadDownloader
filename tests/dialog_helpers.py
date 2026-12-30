"""Exercise real Tk dialogs without racing CustomTkinter's Windows title bar."""
import time
import tkinter as tk


def invoke_dialog_button(button):
    """Return whether a visible button ran its command and closed its dialog."""
    dialog = button.winfo_toplevel()
    deadline = time.monotonic() + 5
    activated = False

    def click():
        nonlocal activated
        visible = button.winfo_exists() and button.winfo_viewable()
        if not visible and time.monotonic() < deadline:
            dialog.after(20, click)
            return
        try:
            if visible:
                button.invoke()
                activated = not dialog.winfo_exists()
        finally:
            if dialog.winfo_exists():
                dialog.destroy()  # Bound the wait even when the command fails.

    # CTk briefly withdraws the window and schedules icon updates after 200 ms.
    dialog.after(250, click)
    tk.Misc.wait_window(dialog)
    return activated
