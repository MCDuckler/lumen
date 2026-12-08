#!/usr/bin/python3
"""A libadwaita window with the usual glass parts (sidebar, header bar buttons, a popover menu
open), for checking GTK glass materials in a headless Lumen:

    lumen-comp --backend headless --shell --spawn 'tools/gtk-glass-sample.py' --shot 9:out.png

GLASS_SAMPLE_NO_POPOVER=1 leaves the menu closed.
"""
import os
import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gio, GLib, Gtk  # noqa: E402


def build(app):
    win = Adw.ApplicationWindow(application=app, title="Glass Sample")
    win.set_default_size(900, 560)

    split = Adw.NavigationSplitView()
    # Sidebar
    side_tv = Adw.ToolbarView()
    side_tv.add_top_bar(Adw.HeaderBar(show_title=True, title_widget=Adw.WindowTitle(title="Sample")))
    lst = Gtk.ListBox(css_classes=["navigation-sidebar"])
    for name, icon in [("Home", "user-home-symbolic"), ("Recent", "document-open-recent-symbolic"),
                       ("Starred", "starred-symbolic"), ("Trash", "user-trash-symbolic")]:
        row = Gtk.Box(spacing=10, margin_start=6)
        row.append(Gtk.Image(icon_name=icon))
        row.append(Gtk.Label(label=name, xalign=0))
        lst.append(row)
    lst.select_row(lst.get_row_at_index(0))
    side_tv.set_content(lst)
    split.set_sidebar(Adw.NavigationPage(child=side_tv, title="Sample"))

    # Content
    tv = Adw.ToolbarView()
    hb = Adw.HeaderBar()
    menu = Gio.Menu()
    for label in ["New Window", "Show Hidden Files", "Preferences", "Keyboard Shortcuts", "About"]:
        menu.append(label, "app.noop")
    mb = Gtk.MenuButton(icon_name="open-menu-symbolic", menu_model=menu)
    hb.pack_end(mb)
    hb.pack_start(Gtk.Button(icon_name="go-previous-symbolic"))
    hb.pack_start(Gtk.Button(icon_name="go-next-symbolic"))
    tv.add_top_bar(hb)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12, margin_top=24, margin_start=24, margin_end=24)
    box.append(Gtk.Label(label="Content", css_classes=["title-1"], xalign=0))
    row = Gtk.Box(spacing=8)
    row.append(Gtk.Button(label="Button"))
    row.append(Gtk.Button(label="Suggested", css_classes=["suggested-action"]))
    row.append(Gtk.Switch(active=True, valign=Gtk.Align.CENTER))
    row.append(Gtk.Entry(placeholder_text="Search"))
    box.append(row)
    tv.set_content(box)
    split.set_content(Adw.NavigationPage(child=tv, title="Content"))

    win.set_content(split)
    act = Gio.SimpleAction(name="noop")
    app.add_action(act)
    win.present()
    if not os.environ.get("GLASS_SAMPLE_NO_POPOVER"):
        GLib.timeout_add(1500, lambda: (mb.popup(), False)[1])


app = Adw.Application(application_id="dev.lumen.GlassSample", flags=Gio.ApplicationFlags.NON_UNIQUE)
app.connect("activate", build)
app.run(None)
