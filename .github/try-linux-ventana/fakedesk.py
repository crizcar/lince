"""Stands in for a desktop's settings portal, panel and notifications."""
import sys
from gi.repository import Gio, GLib

XML = """<node>
<interface name="org.freedesktop.portal.Settings">
 <method name="ReadAll"><arg type="as" direction="in"/><arg type="a{sa{sv}}" direction="out"/></method>
 <signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal></interface>
<interface name="org.kde.StatusNotifierWatcher">
 <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
 <property name="IsStatusNotifierHostRegistered" type="b" access="read"/></interface>
<interface name="org.freedesktop.Notifications">
 <method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/>
 <arg type="s" direction="in"/><arg type="as" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/></method></interface>
</node>"""
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
node = Gio.DBusNodeInfo.new_for_xml(XML)
scheme = int(sys.argv[1]) if len(sys.argv) > 1 else 1


def say(*a): print(*a, flush=True)


def call(conn, sender, path, iface, method, args, inv):
    if method == "ReadAll":
        inv.return_value(GLib.Variant("(a{sa{sv}})", ({
            "org.freedesktop.appearance": {"color-scheme": GLib.Variant("u", scheme), "accent-color": GLib.Variant("(ddd)", (0.9, 0.35, 0.1))},
            "org.gnome.desktop.interface": {"font-name": GLib.Variant("s", "Noto Sans 11"), "icon-theme": GLib.Variant("s", "Adwaita")}},)))
    elif method == "RegisterStatusNotifierItem":
        say("TRAY", args[0]); inv.return_value(None)
    elif method == "Notify":
        say("NOTIFY", args[4].replace("\n", " / ")); inv.return_value(GLib.Variant("(u)", (1,)))


def prop(*a): return GLib.Variant("b", True)


for path, i, name in [("/org/freedesktop/portal/desktop", 0, "org.freedesktop.portal.Desktop"),
                      ("/StatusNotifierWatcher", 1, "org.kde.StatusNotifierWatcher"),
                      ("/org/freedesktop/Notifications", 2, "org.freedesktop.Notifications")]:
    bus.register_object(path, node.interfaces[i], call, prop, None)
    Gio.bus_own_name_on_connection(bus, name, 0, None, None)


def line(ch, cond):
    text = sys.stdin.readline().strip()
    if text.startswith("scheme "):
        bus.emit_signal(None, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings", "SettingChanged",
                        GLib.Variant("(ssv)", ("org.freedesktop.appearance", "color-scheme", GLib.Variant("u", int(text[7:])))))
    return bool(text)


GLib.io_add_watch(sys.stdin, GLib.IO_IN, line)
say("READY")
GLib.MainLoop().run()
