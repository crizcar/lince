"""A window with things to click, which says what was clicked."""
import sys
import gi
kit = sys.argv[1] if len(sys.argv) > 1 else "3"
gi.require_version("Gtk", kit + ".0")
from gi.repository import GLib, Gtk


def said(what): print("CLICKED", what, flush=True)


def build(w):
    grid = Gtk.Grid(row_spacing=24, column_spacing=24, margin_top=24, margin_bottom=24, margin_start=24, margin_end=24)
    for i, name in enumerate(["Uno", "Dos", "Tres"]):
        b = Gtk.Button(label=name); b.connect("clicked", lambda _, n=name: said(n)); grid.attach(b, i, 0, 1, 1)
    c = Gtk.CheckButton(label="Casilla"); c.connect("toggled", lambda _: said("Casilla")); grid.attach(c, 0, 1, 1, 1)
    grid.attach(Gtk.Entry(), 1, 1, 2, 1)
    grid.attach(Gtk.LinkButton(uri="https://example.org", label="Enlace"), 0, 2, 1, 1)
    grid.attach(Gtk.Label(label="Solo texto"), 1, 2, 1, 1)
    w.set_title("Demo"); w.set_default_size(420, 220)
    if kit == "4": w.set_child(grid); w.present()
    else: w.add(grid); w.show_all()


if kit == "4":
    app = Gtk.Application(); app.connect("activate", lambda a: build(Gtk.ApplicationWindow(application=a))); app.run()
else:
    build(Gtk.Window()); Gtk.main()
