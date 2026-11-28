//! rusTorrent.exe, the Windows GUI build. It is the same program as rt.exe, linked as a
//! GUI app so Windows does not open a console window next to it. Command-line use stays
//! with rt.exe, because a GUI app has nowhere to print.

#![windows_subsystem = "windows"]

include!("main.rs");
