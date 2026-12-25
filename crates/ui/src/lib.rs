//! Shared GPUI building blocks.

pub mod code_font;
mod file_icons;
pub mod icons;
pub mod markdown;
mod over_pages;
mod parts;
pub mod theme;
mod tooltip;

pub use file_icons::{
    FileIcon, Hue, IconPack, IconTable, folder_icon, has_folder_icons, icon_pack, set_icon_pack,
};
pub use icons::{Assets, Icon};
pub use over_pages::{begin_frame, over_pages, parts_above_pages};
pub use parts::{
    LIST_INSET, Row, TITLE_HEIGHT, accent_badge, button, button_box, count_badge, inset, menu,
    menu_item, menu_item_off, menu_separator, section_header, section_title, view_title,
};
pub use tooltip::{Tooltip, chevron, icon_button, plain_icon_button, set_menu_open, tooltip};
