//! The TUI's flasher pieces (stage 7b): [`op`], a flash command on a worker thread; [`flasher`], the Flasher tab's
//! steps and forms; [`flasher_ui`], its rendering; [`picker`], install from a release. Stage 8a1: [`editor`], the
//! codeplug editor's state, and [`editor_ui`], the Codeplug tab. [`file_picker`], the shared file picker, and
//! [`paths`], typed path text. [`radio_choice`], the "which radio?" list.
//! [`dmrids_ui`], the DMR IDs tab.

pub mod dmrids_ui;
pub mod editor;
pub mod editor_ui;
pub mod file_picker;
pub mod flasher;
pub mod flasher_ui;
pub mod local_time;
pub mod op;
pub mod paths;
pub mod picker;
pub mod radio_choice;
pub mod settings_ui;
