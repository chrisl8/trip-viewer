"""Stands in for the desktop's document portal while real_app.py tests a Flatpak.

The real one needs FUSE, which doesn't work in the test's sandbox. It gives a
Flatpak access to a file the user chose. Ours may open every file already, and
then the real one answers as this does: no copy is needed.
"""

import os
import sys

from gi.repository import Gio, GLib

# flatpak shows the app's part of this folder to the app.
FOLDER = f"{os.environ['XDG_RUNTIME_DIR']}/doc"
NAME, PATH = "org.freedesktop.portal.Documents", "/org/freedesktop/portal/documents"
INTERFACE = f"""<node><interface name="{NAME}">
  <method name="GetMountPoint"><arg type="ay" direction="out"/></method>
  <method name="AddFull">
    <arg type="ah" direction="in"/><arg type="u" direction="in"/>
    <arg type="s" direction="in"/><arg type="as" direction="in"/>
    <arg type="as" direction="out"/><arg type="a{{sv}}" direction="out"/>
  </method>
  <method name="AddNamedFull">
    <arg type="h" direction="in"/><arg type="ay" direction="in"/><arg type="u" direction="in"/>
    <arg type="s" direction="in"/><arg type="as" direction="in"/>
    <arg type="s" direction="out"/><arg type="a{{sv}}" direction="out"/>
  </method>
  <property name="version" type="u" access="read"/>
</interface></node>"""


def call(_bus, _sender, _path, _interface, method, args, answer):
    if method == "GetMountPoint":
        answer.return_value(GLib.Variant("(ay)", (FOLDER.encode() + b"\0",)))
    elif method == "AddNamedFull":
        answer.return_value(GLib.Variant("(sa{sv})", ("", {})))
    else:
        documents = ["" for _ in args.unpack()[0]]
        answer.return_value(GLib.Variant("(asa{sv})", (documents, {})))


def serve(bus, _name):
    interface = Gio.DBusNodeInfo.new_for_xml(INTERFACE).interfaces[0]
    bus.register_object(PATH, interface, call, lambda *_: GLib.Variant("u", 5), None)


os.makedirs(f"{FOLDER}/by-app/{sys.argv[1]}", exist_ok=True)
Gio.bus_own_name(Gio.BusType.SESSION, NAME, Gio.BusNameOwnerFlags.NONE, serve, None, None)
GLib.MainLoop().run()
