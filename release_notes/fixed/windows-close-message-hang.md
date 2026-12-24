gpui_platform_windows: An app no longer hangs after another program, such as an
installer replacing it, asks all of its windows to close. The app's hidden window
was destroyed too, so it stopped running tasks and could not quit.
