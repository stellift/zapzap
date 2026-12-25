use core::sync::atomic::{AtomicBool, Ordering};
use zapzap_qr::Qr;

use crate::canvas::Canvas;
use crate::chat::{
    find_from, FORWARD_LIST_H, FORWARD_ROW_H, QUICK_REACTIONS, QUOTE_H, REPLY_BAR_H,
    meta_width, sidebar_width, CallKind, CallPhase, CallsItem, ChannelsItem, Chat, ContactsItem, STARRED_ROW_H, Delivery, Focus, StatusItem, Tab, BODY, CALLS_ROW_H, CALLS_VIEW_TOP, CHANNEL_ROW_H, SETTINGS_ENTRIES, SETTINGS_LOGOUT_H, SETTINGS_PHOTO_TOP, SETTINGS_ROWS_TOP, SETTINGS_ROW_H, STATUS_ROW_H, NEW_CHAT_ACTIONS, NEW_CHAT_ROW_H, BUBBLE_PAD_X, BUBBLE_PAD_Y, HEADER_H, INPUT_H, LINE_HEIGHT, LIST_TOP,
    META, PICKER_CELL, PICKER_COLS, PICKER_PAD, PICKER_ROWS, RAIL_W, ROW_H, TICKS_WIDTH,
};
use crate::font::{self, BOLD, MEDIUM};
use crate::icon_ids::Icon;
use crate::icons;

pub struct Theme {
    pub bg_app: u32,
    pub bg_sidebar: u32,
    pub bg_panel: u32,
    pub bg_chat: u32,
    pub bg_selected: u32,
    pub bg_chip: u32,
    pub rail_active: u32,
    pub input_pill: u32,
    pub chip_active: u32,
    pub chip_active_text: u32,
    pub chip_border: u32,
    pub bubble_in: u32,
    pub bubble_out: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_out_meta: u32,
    pub divider: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub read_tick: u32,
    pub scrollbar: u32,
    pub panel_subtle: u32,
    pub panel_icon: u32,
    pub missed: u32,
    pub story_seen: u32,
    pub verified: u32,
    pub follow_bg: u32,
    pub banner_bg: u32,
    pub banner_text: u32,
    pub selection: u32,
    pub find_match: u32,
    pub find_current: u32,
    pub quote_bg_mine: u32,
    pub quote_bg_other: u32,
    pub quote_bar: u32,
    pub button_mine: u32,
    pub button_other: u32,
    pub media_bg: u32,
    pub media_shade: u32,
    pub contact_tints: [(u32, u32); 4],
}

static LIGHT: Theme = Theme {
    bg_app: 0xf7f7f7,
    bg_sidebar: 0xffffff,
    bg_panel: 0xf0f2f2,
    bg_chat: 0xeef1f0,
    bg_selected: 0xe6e9e9,
    bg_chip: 0xffffff,
    rail_active: 0xdfe3e3,
    input_pill: 0xffffff,
    chip_active: 0xd3f2e1,
    chip_active_text: 0x0d5c46,
    chip_border: 0xdadede,
    bubble_in: 0xffffff,
    bubble_out: 0xd5f0e3,
    text_primary: 0x111516,
    text_secondary: 0x5c6668,
    text_out_meta: 0x557267,
    divider: 0xdde1e1,
    accent: 0x128c5e,
    on_accent: 0xffffff,
    read_tick: 0x1583c4,
    scrollbar: 0xbcc2c2,
    panel_subtle: 0x6b7476,
    panel_icon: 0xa9b1b2,
    missed: 0xd92c3f,
    story_seen: 0xc3c9ca,
    verified: 0x0071e3,
    follow_bg: 0xd3f2e1,
    banner_bg: 0xfde3e5,
    banner_text: 0x8a1f2b,
    selection: 0xb6e2ce,
    find_match: 0xffe9a3,
    find_current: 0xffcc33,
    quote_bg_mine: 0xc4e5d6,
    quote_bg_other: 0xf0f2f2,
    quote_bar: 0x6d4fd6,
    button_mine: 0xb6ddca,
    button_other: 0xdfe3e3,
    media_bg: 0xe3e7e7,
    media_shade: 0xffffff,
    contact_tints: [(0xd6ecf8, 0x1579a8), (0xd3f2e1, 0x117a52), (0xfbeccb, 0x8a6414), (0xdbe8fb, 0x1d62b5)],
};

static DARK: Theme = Theme {
    bg_app: 0x161717,
    bg_sidebar: 0x161717,
    bg_panel: 0x1d1f1f,
    bg_chat: 0x161717,
    bg_selected: 0x2d2e2e,
    bg_chip: 0x182229,
    rail_active: 0x343535,
    input_pill: 0x242626,
    chip_active: 0x103529,
    chip_active_text: 0xd9fdd3,
    chip_border: 0x2d2e2e,
    bubble_in: 0x242626,
    bubble_out: 0x144d37,
    text_primary: 0xfafafa,
    text_secondary: 0xa2a3a3,
    text_out_meta: 0xa1b8af,
    divider: 0x2d2e2e,
    accent: 0x21c063,
    on_accent: 0x0b0c0c,
    read_tick: 0x53bdeb,
    scrollbar: 0x4a4b4b,
    panel_subtle: 0xa5a6a6,
    panel_icon: 0x4a4c4c,
    missed: 0xfb5061,
    story_seen: 0x424445,
    verified: 0x007bfc,
    follow_bg: 0x103529,
    banner_bg: 0x4a2a2e,
    banner_text: 0xf5c2c7,
    selection: 0x245c3c,
    find_match: 0x6b5a1e,
    find_current: 0xb08d1a,
    quote_bg_mine: 0x0f3a2b,
    quote_bg_other: 0x1b1d1d,
    quote_bar: 0xa48ff5,
    button_mine: 0x1f6a4a,
    button_other: 0x3b3f3f,
    media_bg: 0x232626,
    media_shade: 0x161717,
    contact_tints: [(0x092c3d, 0x53bdeb), (0x0e3a2a, 0x21c063), (0x362c1f, 0xffd279), (0x092642, 0x53a6fd)],
};

static USE_DARK: AtomicBool = AtomicBool::new(false);

pub fn use_dark_theme() {
    USE_DARK.store(true, Ordering::Relaxed);
}

pub fn theme() -> &'static Theme {
    if USE_DARK.load(Ordering::Relaxed) {
        &DARK
    } else {
        &LIGHT
    }
}

const AVATAR_INITIAL: u32 = 0xfafafa;
const AVATAR_COLORS: [u32; 8] = [0x2e7d6b, 0x7b5ea7, 0xc2683c, 0x3c7fc2, 0xb5485a, 0x8a8f3a, 0x2f8f9d, 0x9a6b3a];

const NAME: u16 = 16;
const NAME_BOLD: u16 = 16 | BOLD;
const TITLE: u16 = 17 | BOLD;
const LIST_TITLE: u16 = 22 | BOLD;
const CHIP: u16 = 14 | MEDIUM;
const TINY_MEDIUM: u16 = 12 | MEDIUM;
const SECTION: u16 = 16 | MEDIUM;
const SCREEN_TITLE: u16 = 22;
const EMPTY_TITLE: u16 = 32;
const LABEL: u16 = 12;
const INPUT_TEXT: u16 = 15;
const INITIAL_BIG: u16 = 20 | BOLD;
const INITIAL_SMALL: u16 = 17 | BOLD;
const PREVIEW: u16 = 14;
const NOTICE: u16 = 17;

const BUBBLE_MARGIN: i32 = 28;
const BUBBLE_RADIUS: i32 = 8;
const TAIL: i32 = 8;
const SEND_RADIUS: i32 = 20;

const QR_MODULE_PX: i32 = 6;
const QR_QUIET_MODULES: i32 = 4;
const QR_DARK: u32 = 0x000000;
const QR_LIGHT: u32 = 0xffffff;

pub fn notice(c: &mut Canvas, text: &str) {
    c.fill_rect(0, 0, c.w, c.h, theme().bg_app);
    centered(c, c.w / 2, c.h / 2, NOTICE, theme().text_secondary, text);
}

pub fn login(c: &mut Canvas, qr: &Qr) {
    let side = (zapzap_qr::SIZE as i32 + 2 * QR_QUIET_MODULES) * QR_MODULE_PX;
    let left = (c.w - side) / 2;
    let top = (c.h - side) / 2;
    c.fill_rect(0, 0, c.w, c.h, theme().bg_app);
    c.fill_round_rect(left, top, side, side, 12, QR_LIGHT);

    let (origin_x, origin_y) = (left + QR_QUIET_MODULES * QR_MODULE_PX, top + QR_QUIET_MODULES * QR_MODULE_PX);
    let first = ((c.y0 - origin_y) / QR_MODULE_PX).max(0) as usize;
    let last = (((c.y0 + c.rows - origin_y) / QR_MODULE_PX + 1).max(0) as usize).min(zapzap_qr::SIZE);
    for module_y in first..last {
        for module_x in 0..zapzap_qr::SIZE {
            if qr.is_dark(module_x, module_y) {
                let (x, y) = (origin_x + module_x as i32 * QR_MODULE_PX, origin_y + module_y as i32 * QR_MODULE_PX);
                c.fill_rect(x, y, QR_MODULE_PX, QR_MODULE_PX, QR_DARK);
            }
        }
    }

    centered(c, c.w / 2, top - 28, TITLE, theme().text_primary, "Conecte o ZapZap ao WhatsApp");
    centered(c, c.w / 2, top + side + 32, PREVIEW, theme().text_secondary, "Abra o WhatsApp > Aparelhos conectados > Conectar um aparelho");
}

pub fn chat_screen(c: &mut Canvas, chat: &Chat) {
    let side = sidebar_width(c.w);
    c.fill_rect(0, 0, c.w, c.h, theme().bg_panel);
    match chat.tab {
        Tab::Chats => {
            if chat.open {
                conversation(c, side, chat);
            } else {
                welcome(c, side, chat);
            }
            if chat.new_chat {
                new_chat_sidebar(c, side, chat);
            } else if chat.starred_open {
                starred_sidebar(c, side, chat);
            } else {
                sidebar(c, side, chat);
            }
        }
        Tab::Calls => {
            calls_pane(c, side);
            if chat.dialpad_open {
                dialpad_sidebar(c, side, chat);
            } else {
                calls_sidebar(c, side, chat);
            }
        }
        Tab::Status => {
            empty_pane(c, side, Icon::StatusBig, "Compartilhe atualizações de status", "Compartilhe fotos, vídeos e textos que desaparecem após 24 horas.");
            status_sidebar(c, side, chat);
        }
        Tab::Channels => {
            empty_pane(
                c,
                side,
                Icon::ChannelsBig,
                "Encontrar canais",
                "Entretenimento, esportes, notícias, estilo de vida, pessoas e muito mais. Siga os canais do seu interesse.",
            );
            channels_sidebar(c, side, chat);
        }
        Tab::Settings => {
            welcome(c, side, chat);
            settings_sidebar(c, side, chat);
        }
    }
    rail(c, chat);
    if chat.menu_open {
        header_menu(c, side, chat.tab);
    }
    match chat.call_phase {
        CallPhase::Idle => {}
        CallPhase::Incoming => incoming_call(c, chat),
        CallPhase::Ringing | CallPhase::Active | CallPhase::Ended => call_screen(c, chat),
    }
    if chat.info_open && chat.open && chat.tab == Tab::Chats {
        info_panel(c, chat);
    }
    if chat.chat_menu_open {
        conversation_menu(c, chat);
    }
    if chat.forward_open {
        forward_dialog(c, chat);
    }
    if chat.dialog_open {
        dialog(c, chat);
    }
}

const CHATS_MENU: [(Icon, &str, bool); 7] = [
    (Icon::MenuGroup, "Novo grupo", false),
    (Icon::MenuArchive, "Arquivadas", false),
    (Icon::MenuStar, "Mensagens favoritas", false),
    (Icon::MenuSelect, "Selecionar conversas", false),
    (Icon::MenuChats, "Marcar todas como lidas", true),
    (Icon::MenuLock, "Bloqueio do app", false),
    (Icon::MenuLogout, "Desconectar", false),
];
const STATUS_MENU: [(Icon, &str, bool); 1] = [(Icon::MenuLock, "Privacidade do Status", false)];

fn header_menu_width(entries: &[(Icon, &str, bool)]) -> i32 {
    let widest = entries.iter().map(|&(_, label, _)| font::measure_exact(label, PREVIEW)).max().unwrap_or(0);
    (widest * 2 + 64) / 128 + 61
}

pub fn chats_menu_entry_at(x: i32, y: i32, side: i32) -> Option<usize> {
    let left = side - 107;
    if x < left || x >= left + header_menu_width(&CHATS_MENU) || y < 61 {
        return None;
    }
    let slot = (y - 61) / 36;
    (slot <= 4).then_some(slot as usize)
}

fn header_menu(c: &mut Canvas, side: i32, tab: Tab) {
    let entries: &[(Icon, &str, bool)] = if tab == Tab::Status { &STATUS_MENU } else { &CHATS_MENU };
    let width = header_menu_width(entries);
    let dividers = entries.iter().filter(|entry| entry.2).count() as i32;
    let height = 10 + entries.len() as i32 * 36 + dividers * 9;
    let (x, top) = (side - 107, 56);
    c.fill_round_rect(x, top, width, height, 16, theme().chip_border);
    c.fill_round_rect(x + 1, top + 1, width - 2, height - 2, 15, theme().bg_sidebar);
    let mut y = top + 5;
    for &(icon, label, divider) in entries {
        icons::draw(c, x + 16, y + 9, icon, theme().text_primary);
        font::draw(c, x + 45, y + 23, PREVIEW, theme().text_primary, label);
        y += 36;
        if divider {
            c.fill_rect(x + 13, y + 4, width - 26, 1, theme().chip_border);
            y += 9;
        }
    }
}

const CONVERSATION_MENU_W: i32 = 228;

fn conversation_menu_labels(chat: &Chat) -> [&'static str; 5] {
    ["Dados do contato", if chat.conversation(chat.selected).silenced { "Reativar notificações" } else { "Silenciar notificações" }, "Fechar conversa", "Limpar conversa", "Apagar conversa"]
}

fn conversation_menu(c: &mut Canvas, chat: &Chat) {
    let labels = conversation_menu_labels(chat);
    let (w, h) = (CONVERSATION_MENU_W, 10 + labels.len() as i32 * 36);
    let (x, top) = (c.w - w - 12, 56);
    c.fill_round_rect(x, top, w, h, 16, theme().chip_border);
    c.fill_round_rect(x + 1, top + 1, w - 2, h - 2, 15, theme().bg_sidebar);
    for (slot, label) in labels.into_iter().enumerate() {
        font::draw(c, x + 24, top + 5 + slot as i32 * 36 + 23, PREVIEW, theme().text_primary, label);
    }
}

pub fn conversation_menu_entry_at(x: i32, y: i32, window_w: i32) -> Option<usize> {
    let left = window_w - CONVERSATION_MENU_W - 12;
    if x < left || x >= left + CONVERSATION_MENU_W || y < 61 {
        return None;
    }
    let slot = (y - 61) / 36;
    (slot < 5).then_some(slot as usize)
}

pub const INFO_W: i32 = 360;
const INFO_ROW_H: i32 = 56;
const INFO_ROWS_TOP: i32 = 344;

pub fn over_info(chat: &Chat, x: i32, window_w: i32) -> bool {
    chat.info_open && chat.open && chat.tab == Tab::Chats && x >= window_w - INFO_W
}

fn info_panel(c: &mut Canvas, chat: &Chat) {
    let x0 = c.w - INFO_W;
    let info = chat.conversation(chat.selected);
    c.fill_rect(x0, 0, INFO_W, c.h, theme().bg_sidebar);
    c.fill_rect(x0, 0, 1, c.h, theme().divider);
    cross(c, x0 + 32, HEADER_H / 2, theme().text_primary);
    font::draw(c, x0 + 60, 37, NAME, theme().text_primary, "Dados do contato");
    c.fill_rect(x0 + 1, HEADER_H, INFO_W - 1, 1, theme().divider);
    let center = x0 + INFO_W / 2;
    c.fill_circle(center, 164, 80, AVATAR_COLORS[chat.selected % AVATAR_COLORS.len()]);
    let mut utf8 = [0u8; 4];
    let initial = info.name().chars().next().unwrap_or('?').encode_utf8(&mut utf8);
    centered(c, center, 164 + 10, SCREEN_TITLE, theme().text_primary, initial);
    if font::measure(info.name(), SCREEN_TITLE) <= INFO_W - 48 {
        centered(c, center, 290, SCREEN_TITLE, theme().text_primary, info.name());
    } else {
        fitted(c, x0 + 24, 290, SCREEN_TITLE, theme().text_primary, info.name(), INFO_W - 48);
    }
    centered(c, center, 318, PREVIEW, theme().text_secondary, info.status());
    c.fill_rect(x0 + 1, INFO_ROWS_TOP - 8, INFO_W - 1, 1, theme().divider);
    let right = c.w - 24;
    for row in 0..4 {
        let y = INFO_ROWS_TOP + row * INFO_ROW_H;
        let baseline = y + 33;
        match row {
            0 => {
                font::draw(c, x0 + 24, baseline, NAME, theme().text_primary, "Mensagens favoritas");
                let mut digits = [0u8; 3];
                let text = number_text(chat.starred_count(), &mut digits);
                font::draw(c, right - font::measure(text, PREVIEW), baseline, PREVIEW, theme().text_secondary, text);
            }
            1 => {
                font::draw(c, x0 + 24, baseline, NAME, theme().text_primary, "Silenciar notificações");
                let on = info.silenced;
                c.fill_round_rect(right - 36, y + 18, 36, 20, 10, if on { theme().accent } else { theme().rail_active });
                c.fill_circle(right - if on { 10 } else { 26 }, y + 28, 7, if on { theme().on_accent } else { theme().text_secondary });
            }
            2 => {
                c.fill_rect(x0 + 1, y - 8 + 4, INFO_W - 1, 1, theme().divider);
                font::draw(c, x0 + 24, baseline + 8, NAME, theme().missed, "Limpar conversa");
            }
            _ => font::draw(c, x0 + 24, baseline + 8, NAME, theme().missed, "Apagar conversa"),
        }
    }
}

fn info_row_at(y: i32) -> Option<usize> {
    let row = (y - INFO_ROWS_TOP) / INFO_ROW_H;
    (y >= INFO_ROWS_TOP && row < 4).then_some(row as usize)
}

fn centered(c: &mut Canvas, center_x: i32, baseline: i32, style: u16, color: u32, text: &str) {
    font::draw(c, center_x - font::measure(text, style) / 2, baseline, style, color, text);
}

fn fitted(c: &mut Canvas, x: i32, baseline: i32, style: u16, color: u32, text: &str, max_width: i32) {
    if font::measure(text, style) <= max_width {
        return font::draw(c, x, baseline, style, color, text);
    }
    let room = max_width - font::measure("…", style);
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        if font::measure(&text[..index + ch.len_utf8()], style) > room {
            break;
        }
        end = index + ch.len_utf8();
    }
    font::draw(c, x, baseline, style, color, &text[..end]);
    font::draw(c, x + font::measure(&text[..end], style), baseline, style, color, "…");
}


fn visible_range(text: &str, caret: usize, style: u16, max_width: i32) -> (usize, usize) {
    let mut start = 0;
    while start < caret && font::measure(&text[start..caret], style) > max_width - 4 {
        start += text[start..].chars().next().map_or(1, char::len_utf8);
    }
    let mut end = text.len();
    while end > caret && font::measure(&text[start..end], style) > max_width {
        end -= text[..end].chars().next_back().map_or(1, char::len_utf8);
    }
    (start, end)
}

fn draw_caret(c: &mut Canvas, x: i32, extent: (i32, i32)) {
    c.fill_rect(x, extent.0, 1, extent.1, theme().text_primary);
}

fn edit_text(c: &mut Canvas, text_x: i32, baseline: i32, style: u16, text: &str, caret: (usize, (usize, usize)), max_width: i32, extent: (i32, i32), show_caret: bool) {
    let (cursor, (from, to)) = caret;
    let (start, end) = visible_range(text, cursor, style, max_width);
    let x_at = |at: usize| text_x + font::measure(&text[start..at.clamp(start, end)], style);
    if from != to {
        let (x0, x1) = (x_at(from), x_at(to));
        c.fill_rect(x0, extent.0, x1 - x0, extent.1, theme().selection);
    }
    font::draw(c, text_x, baseline, style, theme().text_primary, &text[start..end]);
    if show_caret {
        draw_caret(c, x_at(cursor) + 1, extent);
    }
}

fn caret_at(text: &str, caret: usize, style: u16, max_width: i32, dx: i32) -> usize {
    let (start, end) = visible_range(text, caret, style, max_width);
    let mut best = (start, i32::MAX);
    for (offset, _) in text[start..end].char_indices().chain(core::iter::once((end - start, ' '))) {
        let gap = (font::measure(&text[start..start + offset], style) - dx).abs();
        if gap < best.1 {
            best = (start + offset, gap);
        }
    }
    best.0
}

pub fn message_caret_at(chat: &Chat, x: i32, window_w: i32) -> usize {
    let side = sidebar_width(window_w);
    let (box_x, box_w) = message_box(side, window_w);
    caret_at(chat.draft.text(), chat.message_caret().0, INPUT_TEXT, box_w - TEXT_INSET - 64, x - (box_x + TEXT_INSET))
}

pub fn search_caret_at(chat: &Chat, x: i32, window_w: i32, icon: bool) -> usize {
    let (box_x, _, box_w, _) = search_box(sidebar_width(window_w));
    caret_at(chat.search.text(), chat.search_caret().0, PREVIEW, box_w - 80, x - (box_x + if icon { 48 } else { 14 }))
}

fn avatar(c: &mut Canvas, cx: i32, cy: i32, radius: i32, color: u32, name: &str) {
    c.fill_circle(cx, cy, radius, color);
    let mut utf8 = [0u8; 4];
    let initial = name.chars().next().unwrap_or('?').encode_utf8(&mut utf8);
    let (style, drop) = if radius >= 24 { (INITIAL_BIG, 7) } else { (INITIAL_SMALL, 6) };
    centered(c, cx, cy + drop, style, AVATAR_INITIAL, initial);
}

fn scrollbar(c: &mut Canvas, x: i32, top: i32, height: i32, offset: i32, max_offset: i32, content: i32) {
    if max_offset <= 0 {
        return;
    }
    let thumb = (height * height / content).clamp(32, height);
    c.fill_round_rect(x, top + (height - thumb) * offset / max_offset, 4, thumb, 2, theme().scrollbar);
}

fn icon_smiley(c: &mut Canvas, cx: i32, cy: i32, color: u32, background: u32) {
    c.fill_circle(cx, cy, 10, color);
    c.fill_circle(cx, cy, 8, background);
    c.fill_circle(cx - 4, cy - 3, 1, color);
    c.fill_circle(cx + 4, cy - 3, 1, color);
    c.fill_rect(cx - 5, cy + 2, 2, 2, color);
    c.fill_rect(cx - 3, cy + 4, 6, 2, color);
    c.fill_rect(cx + 3, cy + 2, 2, 2, color);
}

fn icon_mic(c: &mut Canvas, cx: i32, cy: i32, color: u32) {
    c.fill_round_rect(cx - 4, cy - 10, 8, 14, 4, color);
    c.fill_rect(cx - 7, cy - 2, 2, 6, color);
    c.fill_rect(cx + 5, cy - 2, 2, 6, color);
    c.fill_rect(cx - 5, cy + 4, 10, 2, color);
    c.fill_rect(cx - 1, cy + 6, 2, 4, color);
    c.fill_rect(cx - 4, cy + 10, 8, 2, color);
}

fn icon_send(c: &mut Canvas, cx: i32, cy: i32) {
    c.fill_circle(cx, cy, SEND_RADIUS, theme().accent);
    for dy in -7..=7i32 {
        c.fill_rect(cx - 6, cy + dy, 14 * (7 - dy.abs()) / 7 + 1, 1, theme().text_primary);
    }
}

fn icon_video(c: &mut Canvas, cx: i32, cy: i32, color: u32) {
    c.fill_round_rect(cx - 10, cy - 6, 14, 12, 3, color);
    for i in 0..6 {
        c.fill_rect(cx + 5, cy - 3 - i / 2 + i / 3, 6, 6 + i / 2, color);
    }
}

fn icon_plus(c: &mut Canvas, cx: i32, cy: i32, color: u32) {
    c.fill_rect(cx - 1, cy - 8, 2, 16, color);
    c.fill_rect(cx - 8, cy - 1, 16, 2, color);
}

fn number_text(n: usize, buffer: &mut [u8; 3]) -> &str {
    let n = n.min(999);
    let mut len = 0;
    if n >= 100 {
        buffer[len] = b'0' + (n / 100) as u8;
        len += 1;
    }
    if n >= 10 {
        buffer[len] = b'0' + (n / 10 % 10) as u8;
        len += 1;
    }
    buffer[len] = b'0' + (n % 10) as u8;
    core::str::from_utf8(&buffer[..len + 1]).unwrap_or("")
}

pub fn search_box(sidebar_w: i32) -> (i32, i32, i32, i32) {
    (RAIL_W + 21, HEADER_H + 2, sidebar_w - RAIL_W - 40, 40)
}

const CHIP_Y: i32 = 116;
const CHIP_H: i32 = 32;
const CHIP_PAD: i32 = 16;
const CHIP_GAP: i32 = 8;

pub fn chip_rects(unread: usize) -> [(i32, i32, i32, i32); 2] {
    let first_w = font::measure("Tudo", CHIP) + 2 * CHIP_PAD;
    let mut digits = [0u8; 3];
    let count_w = if unread > 0 { 6 + font::measure(number_text(unread, &mut digits), META) } else { 0 };
    let second_w = font::measure("Não lidas", CHIP) + count_w + 2 * CHIP_PAD;
    let x = RAIL_W + 21;
    [(x, CHIP_Y, first_w, CHIP_H), (x + first_w + CHIP_GAP, CHIP_Y, second_w, CHIP_H)]
}

fn chips(c: &mut Canvas, chat: &Chat) {
    let unread = chat.unread_total();
    for (index, (x, y, w, h)) in chip_rects(unread).into_iter().enumerate() {
        let active = chat.unread_only == (index == 1);
        c.fill_round_rect(x, y, w, h, h / 2, theme().chip_border);
        c.fill_round_rect(x + 1, y + 1, w - 2, h - 2, h / 2 - 1, if active { theme().chip_active } else { theme().bg_sidebar });
        let color = if active { theme().chip_active_text } else { theme().text_secondary };
        let label = if index == 0 { "Tudo" } else { "Não lidas" };
        font::draw(c, x + CHIP_PAD, y + 21, CHIP, color, label);
        if index == 1 && unread > 0 {
            let mut digits = [0u8; 3];
            font::draw(c, x + CHIP_PAD + font::measure(label, CHIP) + 6, y + 21, META, theme().text_secondary, number_text(unread, &mut digits));
        }
    }
}

fn search_field(c: &mut Canvas, side: i32, chat: &Chat, placeholder: &str, icon: bool) {
    let (x, y, box_w, box_h) = search_box(side);
    let focused = chat.focus == Focus::Search;
    let pill = theme().bg_selected;
    if focused {
        c.fill_round_rect(x - 2, y - 2, box_w + 4, box_h + 4, box_h / 2 + 2, theme().accent);
    }
    c.fill_round_rect(x, y, box_w, box_h, box_h / 2, pill);
    if icon {
        icons::draw_centered(c, x + 26, y + box_h / 2, Icon::SearchSmall, theme().text_secondary);
    }
    let text_x = if icon { x + 48 } else { x + 14 };
    let baseline = y + box_h / 2 + 5;
    let query = chat.search.text();
    if query.is_empty() {
        fitted(c, text_x, baseline, PREVIEW, theme().text_secondary, placeholder, box_w - 72);
        if focused && chat.caret_on && chat.window_focused {
            draw_caret(c, text_x, (baseline - 13, 17));
        }
    } else {
        edit_text(c, text_x, baseline, PREVIEW, query, chat.search_caret(), box_w - 80, (baseline - 13, 17), focused && chat.caret_on && chat.window_focused);
    }
}

fn sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    for (row, &index) in chat.visible[..chat.visible_len].iter().enumerate() {
        let y = LIST_TOP + row as i32 * ROW_H - chat.list_scroll;
        if y >= c.y0 + c.rows {
            break;
        }
        if y + ROW_H > c.y0 {
            conversation_row(c, side, y, index as usize, chat);
        }
    }
    if chat.visible_len == 0 {
        let text = if !chat.search.text().is_empty() {
            "Nenhuma conversa encontrada"
        } else if chat.unread_only {
            "Nenhuma conversa não lida"
        } else {
            "Nenhuma conversa ainda"
        };
        centered(c, (RAIL_W + side) / 2, LIST_TOP + 60, PREVIEW, theme().text_secondary, text);
    }

    c.fill_rect(RAIL_W, 0, side - RAIL_W, LIST_TOP, theme().bg_sidebar);
    font::draw(c, RAIL_W + 20, 41, LIST_TITLE, theme().text_primary, "ZapZap");
    if chat.menu_open {
        c.fill_circle(side - 87, HEADER_H / 2, 20, theme().bg_selected);
    }
    icons::draw_centered(c, side - 87, HEADER_H / 2, Icon::Menu, theme().text_primary);
    c.fill_circle(side - 39, HEADER_H / 2, 20, theme().accent);
    icons::draw_centered(c, side - 39, HEADER_H / 2, Icon::NewChat, theme().on_accent);

    search_field(c, side, chat, "Pesquisar ou começar uma nova conversa", true);
    chips(c, chat);
    scrollbar(c, side - 7, LIST_TOP, c.h - LIST_TOP, chat.list_scroll, chat.max_list_scroll(), chat.visible_len as i32 * ROW_H);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

const RAIL_TABS: [(Tab, i32); 4] = [(Tab::Chats, 30), (Tab::Calls, 74), (Tab::Status, 122), (Tab::Channels, 166)];

fn rail(c: &mut Canvas, chat: &Chat) {
    c.fill_rect(0, 0, RAIL_W, c.h, theme().bg_panel);
    for (tab, cy) in RAIL_TABS {
        let active = chat.tab == tab;
        if active {
            c.fill_circle(32, cy, 20, theme().rail_active);
        }
        let (icon, color) = match (tab, active) {
            (Tab::Chats, true) => (Icon::Chats, theme().text_primary),
            (Tab::Chats, false) => (Icon::ChatsOutline, theme().text_secondary),
            (Tab::Calls, true) => (Icon::CallsFilled, theme().text_primary),
            (Tab::Calls, false) => (Icon::Calls, theme().text_secondary),
            (Tab::Status, true) => (Icon::StatusFilled, theme().text_primary),
            (Tab::Status, false) => (Icon::Status, theme().text_secondary),
            (Tab::Channels, true) => (Icon::ChannelsFilled, theme().text_primary),
            (Tab::Channels, false) => (Icon::Channels, theme().text_secondary),
            (Tab::Settings, _) => continue,
        };
        icons::draw_centered(c, 32, cy, icon, color);
    }
    let unread = chat.unread_total();
    if unread > 0 {
        let mut digits = [0u8; 3];
        let text = number_text(unread.min(99), &mut digits);
        let w = (font::measure(text, TINY_MEDIUM) + 6).max(20);
        c.fill_round_rect(34, 4, w + 4, 24, 12, theme().bg_panel);
        c.fill_round_rect(36, 6, w, 20, 10, theme().accent);
        centered(c, 36 + w / 2, 20, TINY_MEDIUM, theme().on_accent, text);
    }
    for (unseen, cy) in [(chat.has_unseen_status(), 122), (chat.has_unread_channel(), 166)] {
        if unseen && chat.tab != Tab::Status && chat.tab != Tab::Channels {
            c.fill_circle(46, cy - 13, 6, theme().bg_panel);
            c.fill_circle(46, cy - 13, 4, theme().accent);
        }
    }
    icons::draw_centered(c, 32, 210, Icon::Communities, theme().text_secondary);
    icons::draw_centered(c, 32, c.h - 74, Icon::Media, theme().text_secondary);
    if chat.tab == Tab::Settings {
        c.fill_circle(32, c.h - 30, 20, theme().rail_active);
    }
    c.fill_circle(32, c.h - 30, 14, theme().accent);
    centered(c, 32, c.h - 25, CHIP, theme().on_accent, "Z");
}

pub fn tab_at(y: i32, window_h: i32) -> Option<Tab> {
    if (y - (window_h - 30)).abs() < 20 {
        return Some(Tab::Settings);
    }
    RAIL_TABS.iter().find(|&&(_, cy)| (y - cy).abs() < 20).map(|&(tab, _)| tab)
}

fn calls_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    let scroll = chat.panel_scroll;
    let content = chat.calls_place(|item, y| {
        let y = y - scroll;
        if y < c.y0 + c.rows && y + CALLS_ROW_H > c.y0 {
            calls_item(c, side, y, item, chat);
        }
    });
    c.fill_rect(RAIL_W, 0, side - RAIL_W, CALLS_VIEW_TOP, theme().bg_sidebar);
    font::draw(c, RAIL_W + 21, 39, SCREEN_TITLE, theme().text_primary, "Ligações");
    icons::draw_centered(c, side - 87, HEADER_H / 2, Icon::Dialpad, theme().text_primary);
    icons::draw_centered(c, side - 39, HEADER_H / 2, Icon::AddCall, theme().text_primary);
    search_field(c, side, chat, "Pesquisar nome, número ou @nomedeusuário", true);
    let view = c.h - CALLS_VIEW_TOP;
    scrollbar(c, side - 7, CALLS_VIEW_TOP, view, scroll, chat.max_panel_scroll(), content - CALLS_VIEW_TOP);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

fn calls_item(c: &mut Canvas, side: i32, y: i32, item: CallsItem, chat: &Chat) {
    let text_x = RAIL_W + 88;
    match item {
        CallsItem::FavoritesHeader => {
            font::draw(c, RAIL_W + 21, y + 37, SECTION, theme().text_primary, "Favoritos");
            let label = "Mostrar tudo";
            let w = font::measure(label, CHIP) + 34;
            let x = side - 29 - w;
            c.fill_round_rect(x, y + 16, w, 32, 16, theme().chip_border);
            c.fill_round_rect(x + 1, y + 17, w - 2, 30, 15, theme().bg_sidebar);
            font::draw(c, x + 17, y + 37, CHIP, theme().accent, label);
        }
        CallsItem::RecentsHeader => font::draw(c, RAIL_W + 21, y + 33, SECTION, theme().text_primary, "Recentes"),
        CallsItem::Favorite(index) => {
            let call = chat.favorite(index);
            avatar(c, RAIL_W + 48, y + 36, 24, AVATAR_COLORS[index % AVATAR_COLORS.len()], call.name());
            fitted(c, text_x, y + 43, NAME, theme().text_primary, call.name(), side - 112 - 16 - text_x);
            icons::draw(c, side - 112, y + 24, Icon::Videocam, theme().text_primary);
            icons::draw(c, side - 64, y + 24, Icon::Calls, theme().text_primary);
        }
        CallsItem::Recent(index) => {
            let call = chat.call(index);
            avatar(c, RAIL_W + 48, y + 36, 24, AVATAR_COLORS[(index + 3) % AVATAR_COLORS.len()], call.name());
            let time_w = font::measure(call.time(), META);
            font::draw(c, side - 34 - time_w, y + 31, META, theme().text_secondary, call.time());
            fitted(c, text_x, y + 31, NAME, theme().text_primary, call.name(), side - 34 - time_w - 8 - text_x);
            let (icon, label, color) = match call.kind {
                CallKind::Received => (Icon::PhoneIncoming, "Ligação recebida", theme().text_secondary),
                CallKind::Missed => (Icon::PhoneIncoming, "Ligação perdida", theme().missed),
                CallKind::Outgoing => (Icon::PhoneOutgoing, "Ligação efetuada", theme().text_secondary),
            };
            icons::draw(c, text_x, y + 40, icon, color);
            font::draw(c, text_x + 19, y + 53, PREVIEW, color, label);
            if call.count > 1 {
                let mut digits = [0u8; 3];
                let after = text_x + 19 + font::measure(label, PREVIEW);
                font::draw(c, after, y + 53, PREVIEW, color, " (");
                let open = font::measure(" (", PREVIEW);
                font::draw(c, after + open, y + 53, PREVIEW, color, number_text(call.count as usize, &mut digits));
                let digits_w = font::measure(number_text(call.count as usize, &mut digits), PREVIEW);
                font::draw(c, after + open + digits_w, y + 53, PREVIEW, color, ")");
            }
        }
    }
}


fn new_chat_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    let scroll = chat.panel_scroll;
    let action_icons = [Icon::GroupAddFilled, Icon::PersonAddFilled, Icon::CommunitiesFilled];
    let content = chat.contacts_place(|item, y| {
        let y = y - scroll;
        if y >= c.y0 + c.rows || y + NEW_CHAT_ROW_H <= c.y0 {
            return;
        }
        match item {
            ContactsItem::Action(index) => {
                c.fill_circle(RAIL_W + 48, y + 32, 24, theme().accent);
                icons::draw_centered(c, RAIL_W + 48, y + 32, action_icons[index], theme().on_accent);
                font::draw(c, RAIL_W + 88, y + 37, NAME, theme().text_primary, NEW_CHAT_ACTIONS[index]);
            }
            ContactsItem::Myself => {
                contact_photo(c, RAIL_W + 48, y + 36, 0);
                let mut label = [0u8; 64];
                let name = chat.profile_name();
                let text = join(&mut label, &["@", name, " (você)"]);
                fitted(c, RAIL_W + 88, y + 30, NAME, theme().text_primary, text, side - 20 - (RAIL_W + 88));
                font::draw(c, RAIL_W + 88, y + 54, PREVIEW, theme().text_secondary, "Mensagens para mim");
            }
            ContactsItem::Number => {
                contact_photo(c, RAIL_W + 48, y + 36, 1);
                let mut label = [0u8; 64];
                let text = join(&mut label, &["Conversar com ", chat.search.text()]);
                fitted(c, RAIL_W + 88, y + 41, NAME, theme().text_primary, text, side - 20 - (RAIL_W + 88));
            }
            ContactsItem::Letter(letter) => {
                let mut utf8 = [0u8; 4];
                font::draw(c, RAIL_W + 27, y + 45, PREVIEW, theme().text_secondary, letter.encode_utf8(&mut utf8));
            }
            ContactsItem::Contact(index) => {
                let contact = chat.contact(index);
                contact_photo(c, RAIL_W + 48, y + 36, index + 1);
                fitted(c, RAIL_W + 88, y + 41, NAME, theme().text_primary, contact.name(), side - 20 - (RAIL_W + 88));
            }
        }
    });
    c.fill_rect(RAIL_W, 0, side - RAIL_W, CALLS_VIEW_TOP, theme().bg_sidebar);
    icons::draw_centered(c, RAIL_W + 31, HEADER_H / 2, Icon::Back, theme().text_primary);
    font::draw(c, RAIL_W + 59, 37, NAME, theme().text_primary, "Nova conversa");
    icons::draw_centered(c, side - 29, HEADER_H / 2, Icon::Dialpad, theme().text_primary);
    search_field(c, side, chat, "Pesquisar nome, número ou @nomedeusuário", true);
    scrollbar(c, side - 7, CALLS_VIEW_TOP, c.h - CALLS_VIEW_TOP, scroll, chat.max_panel_scroll(), content - CALLS_VIEW_TOP);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

fn starred_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    let count = chat.starred_count();
    let scroll = chat.panel_scroll;
    let room = side - 20 - (RAIL_W + 20);
    for nth in 0..count {
        let y = HEADER_H + nth as i32 * STARRED_ROW_H - scroll;
        if y >= c.y0 + c.rows || y + STARRED_ROW_H <= c.y0 {
            continue;
        }
        let Some(index) = chat.starred_nth(nth) else { break };
        let message = chat.index_message(index);
        let time_w = font::measure(message.time(), META);
        fitted(c, RAIL_W + 20, y + 32, NAME, theme().text_primary, chat.conversation_name(message.chat as usize), room - time_w - 8);
        font::draw(c, side - 20 - time_w, y + 32, META, theme().text_secondary, message.time());
        icons::draw(c, RAIL_W + 20, y + 44, Icon::StarSmall, theme().text_secondary);
        let author = if message.outgoing { "Você: " } else { "" };
        let mut line = [0u8; 160];
        let first = message.text().lines().next().unwrap_or("");
        fitted(c, RAIL_W + 38, y + 56, PREVIEW, theme().text_secondary, join(&mut line, &[author, first]), room - 18);
        c.fill_rect(RAIL_W + 20, y + STARRED_ROW_H - 1, side - RAIL_W - 40, 1, theme().divider);
    }
    if count == 0 {
        centered(c, (RAIL_W + side) / 2, 180, PREVIEW, theme().text_secondary, "Nenhuma mensagem favorita");
    }
    c.fill_rect(RAIL_W, 0, side - RAIL_W, HEADER_H, theme().bg_sidebar);
    icons::draw_centered(c, RAIL_W + 31, HEADER_H / 2, Icon::Back, theme().text_primary);
    font::draw(c, RAIL_W + 59, 37, NAME, theme().text_primary, "Mensagens favoritas");
    scrollbar(c, side - 7, HEADER_H, c.h - HEADER_H, scroll, chat.max_panel_scroll(), HEADER_H + count as i32 * STARRED_ROW_H - HEADER_H);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

fn contact_photo(c: &mut Canvas, cx: i32, cy: i32, tint: usize) {
    let (background, person) = theme().contact_tints[tint % theme().contact_tints.len()];
    c.fill_circle(cx, cy, 24, background);
    icons::draw_centered(c, cx, cy, Icon::Person, person);
}

fn join<'a>(buffer: &'a mut [u8], parts: &[&str]) -> &'a str {
    let mut len = 0;
    for part in parts {
        let mut end = part.len().min(buffer.len() - len);
        while !part.is_char_boundary(end) {
            end -= 1;
        }
        buffer[len..len + end].copy_from_slice(&part.as_bytes()[..end]);
        len += end;
    }
    core::str::from_utf8(&buffer[..len]).unwrap_or("")
}

const KEYS: [(char, &str); 11] = [('1', ""), ('2', "ABC"), ('3', "DEF"), ('4', "GHI"), ('5', "JKL"), ('6', "MNO"), ('7', "PQRS"), ('8', "TUV"), ('9', "WXYZ"), ('+', ""), ('0', "")];

fn key_center(side: i32, row: i32, column: i32) -> (i32, i32) {
    let pitch = (side - RAIL_W - 20) / 3;
    (RAIL_W + 11 + pitch * (2 * column + 1) / 2, [222, 306, 390, 492][row as usize])
}

fn dialpad_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    icons::draw_centered(c, RAIL_W + 31, HEADER_H / 2, Icon::Back, theme().text_primary);
    font::draw(c, RAIL_W + 59, 37, NAME, theme().text_primary, "Telefone");
    search_field(c, side, chat, "Telefone", false);
    let hint = if chat.search.text().is_empty() { "Insira um número de telefone para iniciar uma ligação" } else { "Nenhum resultado encontrado" };
    centered(c, (RAIL_W + 1 + side - 9) / 2, 153, PREVIEW, theme().text_secondary, hint);
    for row in 0..4 {
        for column in 0..3 {
            let (cx, cy) = key_center(side, row, column);
            match (row, column) {
                (3, 2) => icons::draw_centered(c, cx, cy, Icon::Backspace, theme().text_primary),
                _ => {
                    let (key, letters) = KEYS[(row * 3 + column) as usize];
                    let mut utf8 = [0u8; 4];
                    centered(c, cx, cy + 14, SCREEN_TITLE, theme().text_primary, key.encode_utf8(&mut utf8));
                    if !letters.is_empty() {
                        centered(c, cx, cy + 41, PREVIEW, theme().text_secondary, letters);
                    }
                }
            }
        }
    }
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

fn key_at(side: i32, x: i32, y: i32) -> Option<char> {
    for row in 0..4 {
        for column in 0..3 {
            let (cx, cy) = key_center(side, row, column);
            if (x - cx).abs() < 45 && (y - cy).abs() < 36 {
                return Some(if (row, column) == (3, 2) { '\u{8}' } else { KEYS[(row * 3 + column) as usize].0 });
            }
        }
    }
    None
}

const INCOMING_H: i32 = 168;

fn incoming_call(c: &mut Canvas, chat: &Chat) {
    dim(c);
    let (w, h) = (500, INCOMING_H);
    let (x, y) = ((c.w - w) / 2, (c.h - h) / 2);
    c.fill_round_rect(x, y, w, h, 18, theme().bg_panel);
    avatar(c, x + 24 + 32, y + 24 + 32, 32, AVATAR_COLORS[3], chat.call_name());
    font::draw(c, x + 24 + 80, y + 47, SCREEN_TITLE, theme().text_primary, chat.call_name());
    font::draw(c, x + 24 + 80, y + 70, PREVIEW, theme().panel_subtle, "Ligação de voz do WhatsApp");
    let (decline, answer) = incoming_buttons(c.w, c.h);
    c.fill_round_rect(decline.0, decline.1, decline.2, decline.3, 18, theme().rail_active);
    centered(c, decline.0 + decline.2 / 2, decline.1 + 23, CHIP, theme().missed, "Recusar");
    c.fill_round_rect(answer.0, answer.1, answer.2, answer.3, 18, theme().accent);
    centered(c, answer.0 + answer.2 / 2, answer.1 + 23, CHIP, theme().on_accent, "Atender");
}

fn incoming_buttons(window_w: i32, window_h: i32) -> ((i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let (x, y) = ((window_w - 500) / 2, (window_h - INCOMING_H) / 2);
    let (decline_w, answer_w) = (font::measure("Recusar", CHIP) + 48, font::measure("Atender", CHIP) + 48);
    let right = x + 500 - 29;
    ((right - answer_w - 12 - decline_w, y + INCOMING_H - 21 - 36, decline_w, 36), (right - answer_w, y + INCOMING_H - 21 - 36, answer_w, 36))
}

fn dim(c: &mut Canvas) {
    let (first, last) = (c.y0.max(0), (c.y0 + c.rows).min(c.h));
    for y in first..last {
        for x in 0..c.w {
            c.blend(x, y, 0x000000, 82);
        }
    }
}

const CALL_CONTROL_R: i32 = 28;

fn call_controls(window_w: i32, window_h: i32) -> ((i32, i32), (i32, i32)) {
    let y = window_h - 88;
    ((window_w / 2 - 44, y), (window_w / 2 + 44, y))
}

fn call_screen(c: &mut Canvas, chat: &Chat) {
    c.fill_rect(0, 0, c.w, c.h, theme().bg_app);
    let cx = c.w / 2;
    let start = cx - (16 + 8 + font::measure("Suas ligações pessoais são protegidas com a criptografia de ponta a ponta", PREVIEW)) / 2;
    icons::draw(c, start, 32, Icon::Lock, theme().panel_subtle);
    font::draw(c, start + 24, 45, PREVIEW, theme().panel_subtle, "Suas ligações pessoais são protegidas com a criptografia de ponta a ponta");

    let middle = c.h / 2 - 40;
    avatar_big(c, cx, middle - 70, 64, chat.call_name());
    centered(c, cx, middle + 44, SCREEN_TITLE, theme().text_primary, chat.call_name());
    let mut buffer = [0u8; 8];
    let status = match chat.call_phase {
        CallPhase::Active => chat.call_clock(&mut buffer),
        CallPhase::Ended => chat.call_reason(),
        _ => "Chamando…",
    };
    centered(c, cx, middle + 76, 16, theme().panel_subtle, status);
    if chat.call_phase == CallPhase::Ended {
        return;
    }

    let (mute, end) = call_controls(c.w, c.h);
    c.fill_circle(mute.0, mute.1, CALL_CONTROL_R, if chat.muted { theme().text_primary } else { theme().rail_active });
    icon_mic(c, mute.0, mute.1, if chat.muted { theme().bg_app } else { theme().text_primary });
    if chat.muted {
        for i in -12..=12 {
            c.fill_rect(mute.0 + i, mute.1 + i, 2, 2, theme().missed);
        }
    }
    c.fill_circle(end.0, end.1, CALL_CONTROL_R, theme().missed);
    icons::draw_centered(c, end.0, end.1, Icon::CallEnd, theme().text_primary);
}

fn avatar_big(c: &mut Canvas, cx: i32, cy: i32, radius: i32, name: &str) {
    c.fill_circle(cx, cy, radius, AVATAR_COLORS[3]);
    let mut utf8 = [0u8; 4];
    let initial = name.chars().next().unwrap_or('?').encode_utf8(&mut utf8);
    centered(c, cx, cy + 10, SCREEN_TITLE, theme().text_primary, initial);
}

fn dialog_layout(window_w: i32, window_h: i32, chat: &Chat) -> ((i32, i32, i32, i32), (i32, i32, i32, i32), Option<(i32, i32, i32, i32)>) {
    let lines = font::lines(chat.dialog_body(), PREVIEW, 452).count().max(3) as i32;
    let height = 200 + 20 * lines;
    let (x, y) = ((window_w - 500) / 2, (window_h - height) / 2);
    let main_label = if chat.confirm_delete.is_some() || chat.confirm_remove.is_some() { "Apagar" } else if chat.confirm_clear.is_some() { "Limpar" } else { "OK" };
    let main_w = font::measure(main_label, CHIP) + 48;
    let top = y + height - 21 - 36;
    let main = (x + 500 - 29 - main_w, top, main_w, 36);
    let cancel = chat.confirming().then(|| {
        let cancel_w = font::measure("Cancelar", CHIP) + 48;
        (main.0 - 12 - cancel_w, top, cancel_w, 36)
    });
    ((x, y, 500, height), main, cancel)
}

fn dialog(c: &mut Canvas, chat: &Chat) {
    dim(c);
    let ((x, y, w, h), main, cancel) = dialog_layout(c.w, c.h, chat);
    c.fill_round_rect(x, y, w, h, 18, theme().bg_panel);
    font::draw(c, x + 24, y + 43, SCREEN_TITLE, theme().text_primary, chat.dialog_title());
    for (index, line) in font::lines(chat.dialog_body(), PREVIEW, 452).enumerate() {
        font::draw(c, x + 24, y + 85 + index as i32 * 20, PREVIEW, theme().panel_subtle, line);
    }
    let label = if chat.confirm_delete.is_some() || chat.confirm_remove.is_some() { "Apagar" } else if chat.confirm_clear.is_some() { "Limpar" } else { "OK" };
    c.fill_round_rect(main.0, main.1, main.2, main.3, 18, if chat.confirming() { theme().missed } else { theme().accent });
    centered(c, main.0 + main.2 / 2, main.1 + 23, CHIP, theme().on_accent, label);
    if let Some(cancel) = cancel {
        c.fill_round_rect(cancel.0, cancel.1, cancel.2, cancel.3, 18, theme().rail_active);
        centered(c, cancel.0 + cancel.2 / 2, cancel.1 + 23, CHIP, theme().text_primary, "Cancelar");
    }
}

pub fn dialog_hit(x: i32, y: i32, window_w: i32, window_h: i32, chat: &Chat) -> Option<bool> {
    let (_, main, cancel) = dialog_layout(window_w, window_h, chat);
    let inside = |r: (i32, i32, i32, i32)| x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3;
    if inside(main) {
        Some(true)
    } else if cancel.is_some_and(inside) {
        Some(false)
    } else {
        None
    }
}

fn scroll_button_center(window_w: i32, window_h: i32) -> (i32, i32) {
    (window_w - 44, window_h - INPUT_H - 34)
}

fn forward_rect(window_w: i32, window_h: i32) -> (i32, i32, i32, i32) {
    let (w, h) = (420, 104 + FORWARD_LIST_H);
    ((window_w - w) / 2, ((window_h - h) / 2).max(8), w, h)
}

fn forward_dialog(c: &mut Canvas, chat: &Chat) {
    dim(c);
    let (x, y, w, h) = forward_rect(c.w, c.h);
    c.fill_round_rect(x, y, w, h, 18, theme().bg_panel);
    let (targets, count) = chat.forward_targets();
    let list_top = y + 64;
    for (row, &index) in targets[..count].iter().enumerate() {
        let top = list_top + row as i32 * FORWARD_ROW_H - chat.forward_scroll;
        if top + FORWARD_ROW_H <= list_top || top >= list_top + FORWARD_LIST_H {
            continue;
        }
        let info = chat.conversation(index as usize);
        avatar(c, x + 48, top + FORWARD_ROW_H / 2, 20, AVATAR_COLORS[index as usize % AVATAR_COLORS.len()], info.name());
        fitted(c, x + 84, top + FORWARD_ROW_H / 2 + 5, NAME, theme().text_primary, info.name(), w - 84 - 24);
    }
    c.fill_rect(x + 8, y, w - 16, 64, theme().bg_panel);
    c.fill_round_rect(x, y, w, 40, 18, theme().bg_panel);
    font::draw(c, x + 24, y + 43, SCREEN_TITLE, theme().text_primary, "Encaminhar para");
    c.fill_rect(x + 8, list_top + FORWARD_LIST_H, w - 16, h - 64 - FORWARD_LIST_H, theme().bg_panel);
    c.fill_round_rect(x, y + h - 40, w, 40, 18, theme().bg_panel);
}

fn forward_hit(x: i32, y: i32, window_w: i32, window_h: i32, chat: &Chat) -> Hit {
    let (bx, by, bw, bh) = forward_rect(window_w, window_h);
    if x < bx || x >= bx + bw || y < by || y >= by + bh {
        return Hit::ForwardOutside;
    }
    let (targets, count) = chat.forward_targets();
    let list_top = by + 64;
    if y >= list_top && y < list_top + FORWARD_LIST_H {
        let row = (y - list_top + chat.forward_scroll) / FORWARD_ROW_H;
        if (row as usize) < count {
            return Hit::ForwardTo(targets[row as usize] as usize);
        }
    }
    Hit::Nothing
}

fn hover_button_center(chat: &Chat, index: usize, window_w: i32) -> Option<(i32, i32)> {
    let side = sidebar_width(window_w);
    let top = HEADER_H - chat.conversation_scroll;
    let mut found = None;
    chat.place(|message, at, _| {
        if chat.index_of(message) != index {
            return;
        }
        let shape = chat.shape_of(message);
        let width = shape.width + 2 * BUBBLE_PAD_X;
        let left = if message.outgoing { window_w - BUBBLE_MARGIN - 4 - width } else { side + BUBBLE_MARGIN };
        let cx = if message.outgoing { left - 24 } else { left + width + 24 };
        found = Some((cx, top + at + 22));
    });
    found
}

pub fn hover_at(chat: &Chat, x: i32, y: i32, window_w: i32) -> Option<usize> {
    if let Some(current) = chat.hover {
        if let Some((cx, cy)) = hover_button_center(chat, current, window_w) {
            if (x - cx).abs() <= 18 && (y - cy).abs() <= 18 {
                return Some(current);
            }
        }
    }
    message_at(chat, x, y, window_w)
}

fn hover_button_hit(chat: &Chat, x: i32, y: i32, window_w: i32) -> Option<usize> {
    let index = chat.hover?;
    let (cx, cy) = hover_button_center(chat, index, window_w)?;
    ((x - cx).pow(2) + (y - cy).pow(2) <= 16 * 16).then_some(index)
}

pub fn hover_button_menu_at(chat: &Chat, index: usize, window_w: i32) -> (i32, i32) {
    hover_button_center(chat, index, window_w).map_or((0, 0), |(cx, cy)| (cx - 30, cy + 18))
}

fn quote_block(c: &mut Canvas, x: i32, y: i32, w: i32, author: &str, text: &str, quoted_is_mine: bool, inside_mine: bool) {
    let (background, bar) = (if inside_mine { theme().quote_bg_mine } else { theme().quote_bg_other }, if quoted_is_mine { theme().accent } else { theme().quote_bar });
    c.fill_round_rect(x, y, w, QUOTE_H - 6, 6, background);
    c.fill_round_rect(x, y, 5, QUOTE_H - 6, 2, bar);
    fitted(c, x + 13, y + 16, TINY_MEDIUM, bar, author, w - 22);
    fitted(c, x + 13, y + 32, BODY, theme().text_secondary, text, w - 22);
}

fn reply_bar(c: &mut Canvas, x0: i32, chat: &Chat) {
    let Some(quoted) = chat.replying_to() else { return };
    let y = c.h - INPUT_H - REPLY_BAR_H;
    c.fill_rect(x0, y, c.w - x0, REPLY_BAR_H, theme().bg_sidebar);
    let (card_x, card_w) = (x0 + 12, c.w - x0 - 24 - 44);
    let bar = if quoted.outgoing { theme().accent } else { theme().quote_bar };
    c.fill_round_rect(card_x, y + 8, card_w, REPLY_BAR_H - 12, 8, theme().input_pill);
    c.fill_round_rect(card_x, y + 8, 5, REPLY_BAR_H - 12, 2, bar);
    fitted(c, card_x + 16, y + 26, TINY_MEDIUM, bar, if chat.editing { "Editar mensagem" } else { chat.author_of(quoted) }, card_w - 28);
    fitted(c, card_x + 16, y + 44, BODY, theme().text_secondary, quoted.text(), card_w - 28);
    cross(c, c.w - 34, y + REPLY_BAR_H / 2, theme().text_secondary);
}

fn reply_close_center(window_w: i32, window_h: i32) -> (i32, i32) {
    (window_w - 34, window_h - INPUT_H - REPLY_BAR_H / 2)
}

const MESSAGE_MENU_ITEMS: [&str; 6] = ["Responder", "Copiar", "Encaminhar", "Favoritar", "Editar", "Apagar para todos"];

fn message_menu_items(chat: &Chat, index: usize) -> usize {
    let message = chat.index_message(index);
    match (message.deleted, message.outgoing) {
        (true, _) => 2,
        (false, false) => 4,
        (false, true) => 6,
    }
}
const REACTION_ROW_H: i32 = 44;

fn message_menu_rect(x: i32, y: i32, window_w: i32, window_h: i32, items: usize) -> (i32, i32, i32, i32) {
    let (w, h) = (212, 10 + REACTION_ROW_H + items as i32 * 36);
    (x.min(window_w - w - 8).max(0), y.min(window_h - h - 8).max(0), w, h)
}

fn message_menu(c: &mut Canvas, chat: &Chat) {
    let Some((index, at_x, at_y)) = chat.message_menu else { return };
    let items = message_menu_items(chat, index);
    let (x, y, w, h) = message_menu_rect(at_x, at_y, c.w, c.h, items);
    c.fill_round_rect(x, y, w, h, 16, theme().chip_border);
    c.fill_round_rect(x + 1, y + 1, w - 2, h - 2, 15, theme().bg_sidebar);
    for (index, emoji) in QUICK_REACTIONS.into_iter().enumerate() {
        if let Some(number) = font::emoji_index(emoji) {
            font::draw_emoji(c, x + 12 + index as i32 * 28, y + 5 + 13, number);
        }
    }
    let plus_x = x + 12 + QUICK_REACTIONS.len() as i32 * 28 + 9;
    c.fill_circle(plus_x, y + 5 + 22, 11, theme().rail_active);
    icon_plus(c, plus_x, y + 5 + 22, theme().text_primary);
    c.fill_rect(x + 12, y + 5 + REACTION_ROW_H - 1, w - 24, 1, theme().chip_border);
    for (slot, label) in MESSAGE_MENU_ITEMS.into_iter().take(items).enumerate() {
        let label = if slot == 3 && chat.index_message(index).starred { "Desfavoritar" } else { label };
        font::draw(c, x + 24, y + 5 + REACTION_ROW_H + slot as i32 * 36 + 23, PREVIEW, if slot == 5 { theme().missed } else { theme().text_primary }, label);
    }
}

pub fn message_at(chat: &Chat, x: i32, y: i32, window_w: i32) -> Option<usize> {
    let side = sidebar_width(window_w);
    let top = HEADER_H - chat.conversation_scroll;
    let mut found = None;
    chat.place(|message, at, _| {
        let shape = chat.shape_of(message);
        let width = shape.width + 2 * BUBBLE_PAD_X;
        let left = if message.outgoing { window_w - BUBBLE_MARGIN - 4 - width } else { side + BUBBLE_MARGIN };
        let (from, to) = (top + at, top + at + shape.height);
        if y >= from && y < to && x >= left && x < left + width {
            found = Some(chat.index_of(message));
        }
    });
    found
}

fn reactions_pill(c: &mut Canvas, bubble_x: i32, bubble_bottom: i32, bubble_w: i32, message: &crate::chat::Message) {
    let shown = message.tally.iter().take_while(|&&code| code != 0).count();
    if shown == 0 {
        return;
    }
    let mut w = 10;
    for slot in 0..shown {
        w += 20 + if message.counts[slot] > 1 { 10 } else { 0 };
    }
    let h = 24;
    let x = if message.outgoing { bubble_x + bubble_w - w - 8 } else { bubble_x + 8 };
    let y = bubble_bottom - 10;
    c.fill_round_rect(x, y, w, h, 12, theme().divider);
    c.fill_round_rect(x + 1, y + 1, w - 2, h - 2, 11, theme().bg_sidebar);
    let mut at = x + 7;
    for slot in 0..shown {
        if let Some(index) = char::from_u32(message.tally[slot]).and_then(font::emoji_index) {
            font::draw_emoji(c, at, y + 3, index);
        }
        at += 20;
        if message.counts[slot] > 1 {
            let mut digits = [0u8; 3];
            font::draw(c, at - 2, y + 17, META, theme().text_secondary, number_text(message.counts[slot] as usize, &mut digits));
            at += 10;
        }
    }
}

pub fn quote_at(chat: &Chat, x: i32, y: i32, window_w: i32) -> Option<usize> {
    let side = sidebar_width(window_w);
    let top = HEADER_H - chat.conversation_scroll;
    let mut found = None;
    chat.place(|message, at, _| {
        let Some(quoted) = chat.quoted_by(message) else { return };
        let shape = chat.shape_of(message);
        let width = shape.width + 2 * BUBBLE_PAD_X;
        let left = if message.outgoing { window_w - BUBBLE_MARGIN - 4 - width } else { side + BUBBLE_MARGIN };
        let (bx, by) = (left + 6, top + at + 6);
        if x >= bx && x < bx + width - 12 && y >= by && y < by + QUOTE_H - 6 + if message.author().is_empty() { 0 } else { crate::chat::AUTHOR_H } {
            found = Some(chat.index_of(quoted));
        }
    });
    found
}

pub fn media_at(chat: &Chat, x: i32, y: i32, window_w: i32) -> Option<usize> {
    let side = sidebar_width(window_w);
    let top = HEADER_H - chat.conversation_scroll;
    let mut found = None;
    chat.place(|message, at, _| {
        let (_, block_h) = message.block();
        if block_h == 0 {
            return;
        }
        let shape = chat.shape_of(message);
        let width = shape.width + 2 * BUBBLE_PAD_X;
        let left = if message.outgoing { window_w - BUBBLE_MARGIN - 4 - width } else { side + BUBBLE_MARGIN };
        let author_h = if message.author().is_empty() { 0 } else { crate::chat::AUTHOR_H };
        let quote_h = if chat.quoted_by(message).is_some() { QUOTE_H } else { 0 };
        let (bx, by) = (left + BUBBLE_PAD_X, top + at + BUBBLE_PAD_Y + author_h + quote_h);
        if x >= bx && x < bx + width - 2 * BUBBLE_PAD_X && y >= by && y < by + block_h {
            found = Some(chat.index_of(message));
        }
    });
    found
}

const FIND_BAR_H: i32 = 56;

fn chevron(c: &mut Canvas, cx: i32, cy: i32, up: bool, color: u32) {
    for step in 0..=6 {
        let y = if up { cy + 3 - step } else { cy - 3 + step };
        c.fill_rect(cx - 6 + step, y, 2, 2, color);
        c.fill_rect(cx + 5 - step, y, 2, 2, color);
    }
}

fn cross(c: &mut Canvas, cx: i32, cy: i32, color: u32) {
    for step in -5..=5 {
        c.fill_rect(cx + step, cy + step, 2, 2, color);
        c.fill_rect(cx + step, cy - step, 2, 2, color);
    }
}

fn find_layout(x0: i32, window_w: i32) -> ((i32, i32, i32, i32), [(i32, i32); 3]) {
    let top = HEADER_H + 8;
    let text_box = (x0 + 16, top, window_w - x0 - 16 - 230, 40);
    let center_y = HEADER_H + FIND_BAR_H / 2;
    (text_box, [(window_w - 108, center_y), (window_w - 68, center_y), (window_w - 28, center_y)])
}

fn find_bar(c: &mut Canvas, x0: i32, chat: &Chat) {
    c.fill_rect(x0, HEADER_H, c.w - x0, FIND_BAR_H, theme().bg_sidebar);
    c.fill_rect(x0, HEADER_H + FIND_BAR_H - 1, c.w - x0, 1, theme().divider);
    let ((x, y, w, h), [up, down, close]) = find_layout(x0, c.w);
    if chat.focus == Focus::Find {
        c.fill_round_rect(x - 2, y - 2, w + 4, h + 4, h / 2 + 2, theme().accent);
    }
    c.fill_round_rect(x, y, w, h, h / 2, theme().bg_selected);
    icons::draw_centered(c, x + 26, y + h / 2, Icon::SearchSmall, theme().text_secondary);
    let baseline = y + h / 2 + 5;
    let query = chat.find_text();
    let show_caret = chat.focus == Focus::Find && chat.caret_on && chat.window_focused;
    if query.is_empty() {
        fitted(c, x + 48, baseline, PREVIEW, theme().text_secondary, "Pesquisar", w - 72);
        if show_caret {
            draw_caret(c, x + 48, (baseline - 13, 17));
        }
    } else {
        edit_text(c, x + 48, baseline, PREVIEW, query, chat.find_caret(), w - 72, (baseline - 13, 17), show_caret);
    }
    if !query.is_empty() {
        let mut digits = [0u8; 3];
        let mut other = [0u8; 3];
        let count = chat.find_count();
        let mut label = [0u8; 24];
        let text = match chat.find_position() {
            Some(position) => join(&mut label, &[number_text(position + 1, &mut digits), " de ", number_text(count, &mut other)]),
            None => "Nenhum resultado",
        };
        font::draw(c, c.w - 132 - font::measure(text, PREVIEW), baseline, PREVIEW, theme().text_secondary, text);
    }
    let active = chat.find_count() > 0;
    chevron(c, up.0, up.1, true, if active { theme().text_primary } else { theme().text_secondary });
    chevron(c, down.0, down.1, false, if active { theme().text_primary } else { theme().text_secondary });
    cross(c, close.0, close.1, theme().text_primary);
}

pub enum FindHit {
    Box(i32),
    Up,
    Down,
    Close,
}

fn find_hit(x: i32, y: i32, x0: i32, window_w: i32) -> Option<FindHit> {
    if y < HEADER_H || y >= HEADER_H + FIND_BAR_H {
        return None;
    }
    let ((bx, by, bw, bh), [up, down, close]) = find_layout(x0, window_w);
    let near = |p: (i32, i32)| (x - p.0).abs() < 20 && (y - p.1).abs() < 20;
    if near(up) {
        Some(FindHit::Up)
    } else if near(down) {
        Some(FindHit::Down)
    } else if near(close) {
        Some(FindHit::Close)
    } else if x >= bx && x < bx + bw && y >= by && y < by + bh {
        Some(FindHit::Box(x))
    } else {
        None
    }
}

pub fn find_caret_at(chat: &Chat, x: i32, window_w: i32) -> usize {
    let side = sidebar_width(window_w);
    let ((bx, _, bw, _), _) = find_layout(side, window_w);
    caret_at(chat.find_text(), chat.find_caret().0, PREVIEW, bw - 72, x - (bx + 48))
}

fn story_ring(c: &mut Canvas, cx: i32, cy: i32, segments: u16, unseen: u16) {
    const TURN: i32 = 3142;
    const RADIUS: i32 = 5908;
    const HALF_STROKE: i32 = 236;
    let segments = segments.max(1) as i32;
    let length = if segments == 1 { TURN } else { (TURN - 100 * segments) / segments };
    for y in (cy - 25).max(c.y0)..(cy + 25).min(c.y0 + c.rows) {
        for x in cx - 25..cx + 25 {
            let (dx, dy) = ((2 * x + 1 - 2 * cx) * 8, (2 * y + 1 - 2 * cy) * 8);
            let distance = isqrt((dx * dx + dy * dy) as u32 * 256) as i32;
            let coverage = (HALF_STROKE - (distance - RADIUS).abs() + 128).clamp(0, 256);
            if coverage == 0 {
                continue;
            }
            let position = turn_fraction(dy, dx, TURN);
            let mut color = None;
            for k in 0..segments {
                let start = if segments == 1 { 0 } else { 50 + k * (length + 100) - 20 };
                let end = if segments == 1 { TURN } else { start + length + 40 };
                if position >= start && position < end {
                    color = Some(if k >= segments - unseen as i32 { theme().accent } else { theme().story_seen });
                    break;
                }
            }
            if let Some(color) = color {
                c.blend(x, y, color, (coverage * 255 / 256) as u8);
            }
        }
    }
}

fn isqrt(value: u32) -> u32 {
    let (mut low, mut high) = (0u32, 46341u32);
    while low < high {
        let mid = (low + high + 1) / 2;
        if mid * mid <= value {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

fn turn_fraction(dy: i32, dx: i32, turn: i32) -> i32 {
    let (ax, ay) = (dx.abs(), dy.abs());
    if ax == 0 && ay == 0 {
        return 0;
    }
    let (small, large) = (ax.min(ay), ax.max(ay));
    let t = small * 4096 / large;
    let eighth = t * (3217 + 1118 * (4096 - t) / 4096) / 4096;
    let quarter = 6434;
    let angle = if ay > ax { quarter - eighth } else { eighth };
    let angle = match (dx >= 0, dy >= 0) {
        (true, true) => angle,
        (false, true) => 2 * quarter - angle,
        (false, false) => 2 * quarter + angle,
        (true, false) => 4 * quarter - angle,
    };
    angle * turn / (4 * quarter)
}

fn empty_pane(c: &mut Canvas, side: i32, icon: Icon, title: &str, hint: &str) {
    let cx = (side + c.w) / 2 + 2;
    let lines = font::lines(hint, 16, 560).count() as i32;
    let height = 91 + 52 + 24 * lines;
    let top = (c.h - height) / 2 - 22;
    icons::draw(c, cx - 32, top, icon, theme().panel_icon);
    centered(c, cx, top + 122, EMPTY_TITLE, theme().text_primary, title);
    for (index, line) in font::lines(hint, 16, 560).enumerate() {
        centered(c, cx, top + 160 + index as i32 * 24, 16, theme().panel_subtle, line);
    }
}

fn panel_header(c: &mut Canvas, side: i32, title: &str) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, HEADER_H, theme().bg_sidebar);
    font::draw(c, RAIL_W + 21, 39, SCREEN_TITLE, theme().text_primary, title);
}

fn status_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    let scroll = chat.panel_scroll;
    let content = chat.status_place(|item, y| {
        let y = y - scroll;
        if y >= c.y0 + c.rows || y + STATUS_ROW_H <= c.y0 {
            return;
        }
        match item {
            StatusItem::Mine => {
                let (cx, cy) = (RAIL_W + 44, y + 36);
                story_ring(c, cx, cy, 1, 0);
                c.fill_circle(cx, cy, 20, AVATAR_COLORS[0]);
                centered(c, cx, cy + 6, INITIAL_SMALL, theme().text_primary, "Z");
                c.fill_circle(cx + 16, cy + 13, 11, theme().bg_sidebar);
                c.fill_circle(cx + 16, cy + 13, 8, theme().accent);
                icons::draw_centered(c, cx + 16, cy + 13, Icon::Add, theme().on_accent);
                font::draw(c, RAIL_W + 79, y + 32, NAME, theme().text_primary, "Meu status");
                font::draw(c, RAIL_W + 79, y + 50, PREVIEW, theme().text_secondary, chat.my_status().time());
            }
            StatusItem::RecentLabel => font::draw(c, RAIL_W + 27, y + 45, PREVIEW, theme().text_secondary, "RECENTE"),
            StatusItem::SeenLabel => font::draw(c, RAIL_W + 27, y + 45, PREVIEW, theme().text_secondary, "VISTO"),
            StatusItem::Story(index) => {
                let story = chat.story(index);
                let (cx, cy) = (RAIL_W + 44, y + 34);
                story_ring(c, cx, cy, story.first, story.second);
                c.fill_circle(cx, cy, 20, AVATAR_COLORS[(index + 1) % AVATAR_COLORS.len()]);
                let mut utf8 = [0u8; 4];
                let initial = story.name().chars().next().unwrap_or('?').encode_utf8(&mut utf8);
                centered(c, cx, cy + 6, INITIAL_SMALL, theme().text_primary, initial);
                fitted(c, RAIL_W + 79, y + 31, NAME, theme().text_primary, story.name(), side - RAIL_W - 79 - 40);
                fitted(c, RAIL_W + 79, y + 53, PREVIEW, theme().text_secondary, story.time(), side - RAIL_W - 79 - 40);
            }
        }
    });
    panel_header(c, side, "Status");
    if chat.menu_open {
        c.fill_circle(side - 87, HEADER_H / 2, 20, theme().bg_selected);
    }
    icons::draw_centered(c, side - 87, HEADER_H / 2, Icon::Menu, theme().text_primary);
    icons::draw_centered(c, side - 39, HEADER_H / 2, Icon::AddCircle, theme().text_primary);
    scrollbar(c, side - 7, HEADER_H, c.h - HEADER_H, scroll, chat.max_panel_scroll(), content - HEADER_H);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

fn channels_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    let scroll = chat.panel_scroll;
    let right = side - 34;
    let content = chat.channels_place(|item, y| {
        let y = y - scroll;
        if y >= c.y0 + c.rows || y + CHANNEL_ROW_H <= c.y0 {
            return;
        }
        match item {
            ChannelsItem::Followed(index) => {
                let channel = chat.channel(index);
                avatar(c, RAIL_W + 48, y + 36, 24, AVATAR_COLORS[(index + 2) % AVATAR_COLORS.len()], channel.name());
                let unread = channel.first > 0;
                let time_w = font::measure(channel.time(), TINY_MEDIUM);
                font::draw(c, right - time_w, y + 31, TINY_MEDIUM, if unread { theme().accent } else { theme().text_secondary }, channel.time());
                fitted(c, RAIL_W + 87, y + 30, NAME, theme().text_primary, channel.name(), right - time_w - 8 - (RAIL_W + 87));
                let mut room = right - (RAIL_W + 87);
                if unread {
                    let mut digits = [0u8; 3];
                    let text = number_text(channel.first as usize, &mut digits);
                    let w = (font::measure(text, TINY_MEDIUM) + 8).max(24);
                    c.fill_round_rect(right - w, y + 39, w, 20, 10, theme().accent);
                    centered(c, right - w / 2, y + 53, TINY_MEDIUM, theme().on_accent, text);
                    room -= w + 8;
                }
                fitted(c, RAIL_W + 87, y + 54, PREVIEW, theme().text_secondary, channel.text(), room);
            }
            ChannelsItem::SuggestionsHeader => font::draw(c, RAIL_W + 21, y + 31, CHIP, theme().text_secondary, "Encontrar canais para seguir"),
            ChannelsItem::Suggestion(index) => {
                let suggestion = chat.suggestion(index);
                avatar(c, RAIL_W + 48, y + 36, 24, AVATAR_COLORS[(index + 5) % AVATAR_COLORS.len()], suggestion.name());
                let button_w = font::measure("Seguir", CHIP) + 32;
                let button_x = side - 31 - button_w;
                let name_room = button_x - 12 - (RAIL_W + 88) - if suggestion.flag { 20 } else { 0 };
                fitted(c, RAIL_W + 88, y + 31, NAME, theme().text_primary, suggestion.name(), name_room);
                if suggestion.flag {
                    let shown = font::measure(suggestion.name(), NAME).min(name_room);
                    icons::draw(c, RAIL_W + 88 + shown + 2, y + 18, Icon::Verified, theme().verified);
                }
                fitted(c, RAIL_W + 88, y + 53, PREVIEW, theme().text_secondary, suggestion.text(), name_room);
                c.fill_round_rect(button_x, y + 20, button_w, 32, 16, theme().follow_bg);
                font::draw(c, button_x + 16, y + 41, CHIP, theme().chip_active_text, "Seguir");
            }
            ChannelsItem::DiscoverBar => {
                let (x, top, w) = (RAIL_W + 11, y + 20, side - RAIL_W - 30);
                c.fill_round_rect(x, top, w, 40, 20, theme().chip_border);
                c.fill_round_rect(x + 1, top + 1, w - 2, 38, 19, theme().bg_sidebar);
                let label = "Descobrir mais";
                let start = x + w / 2 - (20 + 8 + font::measure(label, CHIP)) / 2;
                icons::draw(c, start, top + 10, Icon::Grid, theme().accent);
                font::draw(c, start + 28, top + 25, CHIP, theme().accent, label);
            }
        }
    });
    c.fill_rect(RAIL_W, 0, side - RAIL_W, CALLS_VIEW_TOP, theme().bg_sidebar);
    panel_header(c, side, "Canais");
    icons::draw_centered(c, side - 39, HEADER_H / 2, Icon::AddCircle, theme().text_primary);
    search_field(c, side, chat, "Pesquisar", true);
    scrollbar(c, side - 7, CALLS_VIEW_TOP, c.h - CALLS_VIEW_TOP, scroll, chat.max_panel_scroll(), content - CALLS_VIEW_TOP);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

fn default_photo(c: &mut Canvas, cx: i32, cy: i32) {
    let radius = 60;
    c.fill_circle(cx, cy, radius, theme().panel_icon);
    c.fill_circle(cx, cy - 14, 22, theme().panel_subtle);
    for y in (cy + 14).max(c.y0)..(cy + radius - 1).min(c.y0 + c.rows) {
        let (dy_disc, dy_body) = (y - cy, y - (cy + 66));
        let half_disc = isqrt(((radius - 1) * (radius - 1) - dy_disc * dy_disc).max(0) as u32) as i32;
        let half_body = isqrt((46 * 46 - dy_body * dy_body).max(0) as u32) as i32;
        let half = half_disc.min(half_body);
        c.fill_rect(cx - half, y, 2 * half, 1, theme().panel_subtle);
    }
}

fn settings_sidebar(c: &mut Canvas, side: i32, chat: &Chat) {
    c.fill_rect(RAIL_W, 0, side - RAIL_W, c.h, theme().bg_sidebar);
    let scroll = chat.panel_scroll;
    default_photo(c, (RAIL_W + side) / 2 - 4, SETTINGS_PHOTO_TOP + 60 - scroll);
    let icons_by_row = [Icon::AccountCircle, Icon::Key, Icon::LockBig, Icon::ChatsOutline, Icon::Notifications, Icon::Keyboard, Icon::Help];
    for (index, ((title, hint), icon)) in SETTINGS_ENTRIES.into_iter().zip(icons_by_row).enumerate() {
        let y = SETTINGS_ROWS_TOP + index as i32 * SETTINGS_ROW_H - scroll;
        if y >= c.y0 + c.rows || y + SETTINGS_ROW_H <= c.y0 {
            continue;
        }
        icons::draw(c, RAIL_W + 37, y + 22, icon, theme().text_secondary);
        font::draw(c, RAIL_W + 83, y + 29, NAME, theme().text_primary, title);
        font::draw(c, RAIL_W + 83, y + 51, PREVIEW, theme().text_secondary, hint);
    }
    let y = SETTINGS_ROWS_TOP + SETTINGS_ENTRIES.len() as i32 * SETTINGS_ROW_H - scroll;
    icons::draw(c, RAIL_W + 37, y + 18, Icon::Logout, theme().missed);
    font::draw(c, RAIL_W + 83, y + 35, NAME, theme().missed, "Desconectar");
    c.fill_rect(RAIL_W + 29, y + SETTINGS_LOGOUT_H + 12, side - RAIL_W - 67, 1, theme().divider);

    c.fill_rect(RAIL_W, 0, side - RAIL_W, CALLS_VIEW_TOP, theme().bg_sidebar);
    let name = if chat.profile_name().is_empty() { "Configurações" } else { chat.profile_name() };
    panel_header(c, side, name);
    search_field(c, side, chat, "Pesquisar", true);
    scrollbar(c, side - 7, CALLS_VIEW_TOP, c.h - CALLS_VIEW_TOP, scroll, chat.max_panel_scroll(), chat.settings_height() - CALLS_VIEW_TOP);
    c.fill_rect(side - 1, 0, 1, c.h, theme().divider);
}

const PANE_BUTTONS: [(&str, Icon); 3] = [("Iniciar ligação", Icon::VideoCall), ("Novo link de ligação", Icon::Link), ("Ligar para um telefone", Icon::Dialpad)];

fn pane_button_centers(side: i32, window_w: i32) -> [i32; 3] {
    let cx = (side + window_w) / 2 + 2;
    let gap = 16 * 64;
    let widths = PANE_BUTTONS.map(|(label, _)| font::measure_exact(label, LABEL) + 16 * 64);
    let mut x64 = cx * 64 - (widths.iter().sum::<i32>() + 2 * gap) / 2;
    let mut centers = [0; 3];
    for (center, width) in centers.iter_mut().zip(widths) {
        *center = (x64 + width / 2 + 32) / 64;
        x64 += width + gap;
    }
    centers
}

fn calls_pane(c: &mut Canvas, side: i32) {
    let cx = (side + c.w) / 2 + 2;
    let top = (c.h - 316) / 2 - 12;
    icons::draw(c, cx - 32, top, Icon::VideocamBig, theme().panel_icon);
    centered(c, cx, top + 120, EMPTY_TITLE, theme().text_primary, "Ligações de voz e vídeo");
    let hint = "Compartilhe sua tela, reaja com emojis e muito mais com até 32 pessoas.";
    for (index, line) in font::lines(hint, 16, 480).enumerate() {
        centered(c, cx, top + 158 + index as i32 * 24, 16, theme().panel_subtle, line);
    }

    let centers = pane_button_centers(side, c.w);
    for ((label, icon), center) in PANE_BUTTONS.into_iter().zip(centers) {
        c.fill_circle(center, top + 268, 24, theme().rail_active);
        icons::draw_centered(c, center, top + 268, icon, theme().text_primary);
        centered(c, center, top + 313, LABEL, theme().text_primary, label);
    }

    let note = "Suas ligações pessoais são protegidas com a criptografia de ponta a ponta";
    let start = cx - (16 + 8 + font::measure(note, PREVIEW)) / 2;
    icons::draw(c, start, c.h - 58, Icon::Lock, theme().panel_subtle);
    font::draw(c, start + 24, c.h - 45, PREVIEW, theme().panel_subtle, note);
}

fn conversation_row(c: &mut Canvas, side: i32, y: i32, index: usize, chat: &Chat) {
    let info = chat.conversation(index);
    let selected = chat.open && index == chat.selected;
    let (left, right) = (RAIL_W + 12, side - 12);
    if selected {
        c.fill_round_rect(left, y + 2, right - left, ROW_H - 4, 16, theme().bg_selected);
    }
    avatar(c, RAIL_W + 48, y + ROW_H / 2, 24, AVATAR_COLORS[index % AVATAR_COLORS.len()], info.name());

    let last = chat.last_message(index);
    let mut day_buffer = [0u8; 10];
    let time = last.map_or(info.time(), |message| crate::chat::list_day(message.day, message.time(), &mut day_buffer));
    let preview = last.map_or("", |message| if message.text().is_empty() { message.kind_word() } else { message.text() });
    let unread = info.unread > 0;
    let text_x = RAIL_W + 86;
    let time_w = font::measure(time, META);
    font::draw(c, right - 12 - time_w, y + 31, META, if unread { theme().accent } else { theme().text_secondary }, time);
    fitted(c, text_x, y + 31, NAME, theme().text_primary, info.name(), right - 12 - time_w - 8 - text_x);

    let badge_w = if unread { (font::measure(number_text(info.unread as usize, &mut [0u8; 3]), META) + 10).max(20) } else { 0 };
    let silenced_room = if info.silenced { 22 } else { 0 };
    let badge_room = if unread { badge_w + 12 } else { 0 } + silenced_room;
    let room = right - 12 - badge_room - text_x;
    let draft = chat.draft_of(index);
    if draft.is_empty() {
        fitted(c, text_x, y + 54, PREVIEW, theme().text_secondary, preview, room);
    } else {
        let label = "Rascunho:";
        let label_w = font::measure(label, PREVIEW) + 4;
        font::draw(c, text_x, y + 54, PREVIEW, theme().accent, label);
        fitted(c, text_x + label_w, y + 54, PREVIEW, theme().text_secondary, draft, room - label_w);
    }
    if info.silenced {
        let x = right - 12 - if unread { badge_w + 6 } else { 0 } - 16;
        icons::draw(c, x, y + 41, Icon::Muted, theme().text_secondary);
    }
    if unread {
        let mut digits = [0u8; 3];
        let text = number_text(info.unread as usize, &mut digits);
        let w = badge_w;
        c.fill_round_rect(right - 12 - w, y + 40, w, 20, 10, theme().accent);
        centered(c, right - 12 - w / 2, y + 54, META, theme().on_accent, text);
    }
}

fn welcome(c: &mut Canvas, x0: i32, _chat: &Chat) {
    let cx = (x0 + c.w) / 2;
    let cy = c.h / 2;
    icons::draw_centered(c, cx, cy - 46, Icon::Calls, theme().accent);
    centered(c, cx, cy, SCREEN_TITLE, theme().text_primary, "ZapZap");
    centered(c, cx, cy + 30, PREVIEW, theme().text_secondary, "Escolha uma conversa para começar.");
}

fn conversation(c: &mut Canvas, x0: i32, chat: &Chat) {
    let w = c.w - x0;
    c.fill_rect(x0, 0, w, c.h, theme().bg_chat);
    let content_top = HEADER_H - chat.conversation_scroll;

    let text_limit = chat.text_limit();
    let mut chip_day = None;
    let content = chat.place(|message, y, starts_run| {
        if chip_day != Some(message.day) {
            chip_day = Some(message.day);
            day_chip(c, x0, w, content_top + y - crate::chat::DAY_CHIP_ROW, message.day);
        }
        bubble(c, x0, content_top + y, message, starts_run, text_limit, chat)
    });
    if chip_day.is_none() {
        day_chip(c, x0, w, content_top + crate::chat::CONVERSATION_TOP - crate::chat::DAY_CHIP_ROW, crate::chat::today());
    }

    let info = chat.conversation(chat.selected);
    c.fill_rect(x0, 0, w, HEADER_H, theme().bg_sidebar);
    avatar(c, x0 + 36, HEADER_H / 2, 20, AVATAR_COLORS[chat.selected % AVATAR_COLORS.len()], info.name());
    font::draw(c, x0 + 71, 27, NAME_BOLD, theme().text_primary, info.name());
    font::draw(c, x0 + 71, 46, META, theme().text_secondary, info.status());
    icon_video(c, c.w - 204, HEADER_H / 2, theme().text_primary);
    icons::draw_centered(c, c.w - 148, HEADER_H / 2, Icon::Calls, theme().text_primary);
    icons::draw_centered(c, c.w - 92, HEADER_H / 2, Icon::Search, theme().text_primary);
    if chat.chat_menu_open {
        c.fill_circle(c.w - 36, HEADER_H / 2, 20, theme().bg_selected);
    }
    icons::draw_centered(c, c.w - 36, HEADER_H / 2, Icon::Menu, theme().text_primary);

    if !chat.banner.text().is_empty() {
        c.fill_rect(x0, HEADER_H, w, 30, theme().banner_bg);
        centered(c, x0 + w / 2, HEADER_H + 20, PREVIEW, theme().banner_text, chat.banner.text());
    }
    if chat.find_open {
        find_bar(c, x0, chat);
    }
    reply_bar(c, x0, chat);
    if !chat.at_bottom() {
        let (cx, cy) = scroll_button_center(c.w, c.h - chat.reply_bar_h());
        c.fill_circle(cx, cy, 21, theme().divider);
        c.fill_circle(cx, cy, 20, theme().bg_sidebar);
        chevron(c, cx, cy, false, theme().text_secondary);
        if chat.below_count > 0 {
            let mut digits = [0u8; 3];
            let text = number_text(chat.below_count as usize, &mut digits);
            let w = (font::measure(text, TINY_MEDIUM) + 10).max(20);
            c.fill_round_rect(cx + 8, cy - 32, w, 20, 10, theme().accent);
            centered(c, cx + 8 + w / 2, cy - 18, TINY_MEDIUM, theme().on_accent, text);
        }
    }
    input_bar(c, x0, chat);
    scrollbar(c, c.w - 7, HEADER_H, chat.viewport_height(), chat.conversation_scroll, chat.max_conversation_scroll(), content);
    message_menu(c, chat);
    if chat.picker_open {
        emoji_picker(c, x0, chat);
    }
}

pub fn picker_rect(sidebar_w: i32, window_h: i32) -> (i32, i32, i32, i32) {
    let (w, h) = (PICKER_COLS as i32 * PICKER_CELL + 2 * PICKER_PAD, PICKER_ROWS as i32 * PICKER_CELL + 2 * PICKER_PAD);
    (sidebar_w + 60, window_h - INPUT_H - h - 6, w, h)
}

fn emoji_picker(c: &mut Canvas, x0: i32, chat: &Chat) {
    let (x, y, w, h) = picker_rect(x0, c.h);
    c.fill_round_rect(x - 1, y - 1, w + 2, h + 2, 13, theme().bg_selected);
    c.fill_round_rect(x, y, w, h, 12, theme().bg_panel);
    let total = font::emoji_total();
    for row in 0..PICKER_ROWS {
        for col in 0..PICKER_COLS {
            let index = (chat.picker_row + row) * PICKER_COLS + col;
            if index < total {
                let (cell_x, cell_y) = (x + PICKER_PAD + col as i32 * PICKER_CELL + (PICKER_CELL - 18) / 2, y + PICKER_PAD + row as i32 * PICKER_CELL + (PICKER_CELL - 18) / 2);
                font::draw_emoji(c, cell_x, cell_y, index);
            }
        }
    }
    let last_row = total.div_ceil(PICKER_COLS).saturating_sub(PICKER_ROWS);
    scrollbar(c, x + w - 6, y + PICKER_PAD, h - 2 * PICKER_PAD, chat.picker_row as i32, last_row as i32, total.div_ceil(PICKER_COLS) as i32 * PICKER_CELL);
}

pub fn in_picker(x: i32, y: i32, window_w: i32, window_h: i32) -> bool {
    let (px, py, w, h) = picker_rect(sidebar_width(window_w), window_h);
    x >= px && x < px + w && y >= py && y < py + h
}

const WRAPS: usize = 8;
const WRAP_LINES: usize = 96;

#[derive(Clone, Copy)]
struct Wrap {
    text: usize,
    len: usize,
    count: usize,
    lines: [(u16, u16); WRAP_LINES],
}

static mut WRAPPED: [Wrap; WRAPS] = [Wrap { text: 0, len: 0, count: 0, lines: [(0, 0); WRAP_LINES] }; WRAPS];
static mut NEXT_WRAP: usize = 0;

pub fn new_frame() {
    let wraps = unsafe { &mut *core::ptr::addr_of_mut!(WRAPPED) };
    for wrap in wraps {
        wrap.text = 0;
    }
}

fn wrapped(text: &str, limit: i32) -> impl Iterator<Item = &str> {
    let wraps = unsafe { &mut *core::ptr::addr_of_mut!(WRAPPED) };
    let found = wraps.iter().position(|wrap| wrap.len == text.len() && wrap.text == text.as_ptr() as usize);
    let at = found.unwrap_or_else(|| {
        let next = unsafe { &mut *core::ptr::addr_of_mut!(NEXT_WRAP) };
        let at = *next;
        *next = (at + 1) % WRAPS;
        let wrap = &mut wraps[at];
        (wrap.text, wrap.len, wrap.count) = (text.as_ptr() as usize, text.len(), 0);
        for line in font::lines(text, BODY, limit).take(WRAP_LINES) {
            let start = line.as_ptr() as usize - text.as_ptr() as usize;
            wrap.lines[wrap.count] = (start as u16, (start + line.len()) as u16);
            wrap.count += 1;
        }
        at
    });
    let wrap = &wraps[at];
    wrap.lines[..wrap.count].iter().map(move |&(start, end)| &text[start as usize..end as usize])
}

fn bubble(c: &mut Canvas, x0: i32, y: i32, message: &crate::chat::Message, starts_run: bool, text_limit: i32, chat: &Chat) {
    let shape = chat.shape_of(message);
    if y >= c.y0 + c.rows || y + shape.height + crate::chat::REACTION_H <= c.y0 {
        return;
    }
    let width = shape.width + 2 * BUBBLE_PAD_X;
    let x = if message.outgoing { c.w - BUBBLE_MARGIN - 4 - width } else { x0 + BUBBLE_MARGIN };
    let flashed = chat.flash == Some(chat.index_of(message));
    let color = match (message.outgoing, flashed) {
        (true, false) => theme().bubble_out,
        (true, true) => theme().button_mine,
        (false, false) => theme().bubble_in,
        (false, true) => theme().button_other,
    };
    c.fill_round_rect(x, y, width, shape.height, BUBBLE_RADIUS, color);
    if starts_run {
        for i in 0..TAIL {
            let reach = TAIL - i;
            let left = if message.outgoing { x + width - TAIL } else { x - reach };
            c.fill_rect(left, y + i, reach + TAIL, 1, color);
        }
    }

    if chat.hover == Some(chat.index_of(message)) && !message.deleted && message.id().len() > 0 {
        let bx = if message.outgoing { x - 24 } else { x + width + 24 };
        c.fill_circle(bx, y + 22, 15, theme().bg_sidebar);
        icon_smiley(c, bx, y + 22, theme().text_secondary, theme().bg_sidebar);
    }
    let query = chat.find_query();
    let highlight = if chat.is_current_find(message) { theme().find_current } else { theme().find_match };
    let author_h = if message.author().is_empty() { 0 } else { crate::chat::AUTHOR_H };
    if author_h > 0 {
        fitted(c, x + BUBBLE_PAD_X, y + 18, TINY_MEDIUM, theme().accent, message.author(), width - 2 * BUBBLE_PAD_X);
    }
    let quote_offset = author_h + match chat.quoted_by(message) {
        Some(quoted) => {
            quote_block(c, x + 6, y + 6 + author_h, width - 12, chat.author_of(quoted), quoted.text(), quoted.outgoing, message.outgoing);
            QUOTE_H
        }
        None => 0,
    };
    let (_, block_h) = message.block();
    let quote_offset = if block_h > 0 {
        media_block(c, x + BUBBLE_PAD_X, y + BUBBLE_PAD_Y + quote_offset, width - 2 * BUBBLE_PAD_X, block_h, message, chat);
        quote_offset + block_h + crate::chat::BLOCK_GAP
    } else {
        quote_offset
    };
    for (index, line) in wrapped(message.text(), text_limit).enumerate() {
        let baseline = y + BUBBLE_PAD_Y + 14 + quote_offset + index as i32 * LINE_HEIGHT;
        let mut from = 0;
        while let Some((start, end)) = find_from(line, query, from) {
            let left = x + BUBBLE_PAD_X + font::measure(&line[..start], BODY);
            c.fill_round_rect(left - 1, baseline - 13, font::measure(&line[start..end], BODY) + 2, 17, 3, highlight);
            from = end;
        }
        font::draw(c, x + BUBBLE_PAD_X, baseline, BODY, if message.deleted { theme().text_secondary } else { theme().text_primary }, line);
    }

    let baseline = y + shape.height - BUBBLE_PAD_Y - if shape.time_inline { 5 } else { 3 };
    let right = x + width - BUBBLE_PAD_X;
    let time_x = right - meta_width(message.time(), message.outgoing, false);
    font::draw(c, time_x, baseline, META, if message.outgoing { theme().text_out_meta } else { theme().text_secondary }, message.time());
    if message.starred {
        icons::draw(c, time_x - crate::chat::STAR_WIDTH + 1, baseline - 11, Icon::StarSmall, if message.outgoing { theme().text_out_meta } else { theme().text_secondary });
    }
    if message.outgoing {
        let (icon, tick) = match message.delivery {
            Delivery::Sent => (Icon::Check, theme().text_out_meta),
            Delivery::Delivered => (Icon::CheckDouble, theme().text_out_meta),
            Delivery::Read => (Icon::CheckDouble, theme().read_tick),
            Delivery::Failed => return,
        };
        let ticks_x = right - TICKS_WIDTH;
        icons::draw(c, ticks_x, baseline - 13, icon, tick);
    }
    reactions_pill(c, x, y + shape.height, width, message);
}

fn media_block(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, message: &crate::chat::Message, chat: &Chat) {
    use crate::chat::{MEDIA_AUDIO, MEDIA_DOCUMENT};
    if y >= c.y0 + c.rows || y + h <= c.y0 {
        return;
    }
    let inside = if message.outgoing { theme().quote_bg_mine } else { theme().quote_bg_other };
    match message.kind {
        MEDIA_AUDIO => {
            c.fill_round_rect(x, y, w, h, 8, inside);
            c.fill_circle(x + 24, y + h / 2, 16, theme().text_secondary);
            for column in 0..10 {
                let half = (10 - column) * 6 / 10;
                c.fill_rect(x + 19 + column, y + h / 2 - half, 1, 2 * half + 1, inside);
            }
            c.fill_rect(x + 52, y + h / 2, w - 68, 2, theme().text_secondary);
            c.fill_circle(x + 52, y + h / 2 + 1, 4, theme().text_secondary);
            font::draw(c, x + 52, y + h - 6, META, theme().text_secondary, message.label());
        }
        MEDIA_DOCUMENT => {
            c.fill_round_rect(x, y, w, h, 8, inside);
            icons::draw_centered(c, x + 28, y + h / 2, Icon::Description, theme().text_secondary);
            fitted(c, x + 54, y + h / 2 + 5, BODY, theme().text_primary, message.label(), w - 66);
        }
        kind => {
            c.fill_round_rect(x, y, w, h, 6, theme().media_bg);
            match chat.thumb_of(message) {
                Some((pixels, tw, th)) => draw_thumb(c, x, y, w, h, pixels, tw, th),
                None => centered(c, x + w / 2, y + h / 2 + 5, PREVIEW, theme().text_secondary, message.kind_word()),
            }
            if kind == crate::chat::MEDIA_VIDEO {
                c.fill_circle(x + w / 2, y + h / 2, 22, theme().media_shade);
                for column in 0..14 {
                    let half = (14 - column) * 9 / 14;
                    c.fill_rect(x + w / 2 - 6 + column, y + h / 2 - half, 1, 2 * half + 1, theme().text_primary);
                }
                let label = message.label();
                let chip = font::measure(label, META) + 12;
                c.fill_round_rect(x + 6, y + h - 24, chip, 18, 6, theme().media_shade);
                font::draw(c, x + 12, y + h - 10, META, theme().text_primary, label);
            }
        }
    }
}

fn draw_thumb(c: &mut Canvas, x: i32, y: i32, w: i32, h: i32, pixels: &[u16], tw: usize, th: usize) {
    const RADIUS: i32 = 6;
    let side = crate::chat::THUMB_SIDE;
    let unpack = |p: u16| ((p >> 11) as u32 * 255 / 31, ((p >> 5) & 63) as u32 * 255 / 63, (p & 31) as u32 * 255 / 31);
    for row in y.max(c.y0)..(y + h).min(c.y0 + c.rows) {
        let dy = row - y;
        let fy = (((dy * 2 + 1) * th as i32 * 128 / h) - 128).clamp(0, (th as i32 - 1) * 256);
        let (y0, wy) = ((fy >> 8) as usize, (fy & 255) as u32);
        let y1 = (y0 + 1).min(th - 1);
        for dx in 0..w {
            let (cx, cy) = (dx.min(w - 1 - dx), dy.min(h - 1 - dy));
            if cx < RADIUS && cy < RADIUS && (RADIUS - cx - 1).pow(2) + (RADIUS - cy - 1).pow(2) > RADIUS * RADIUS {
                continue;
            }
            let fx = (((dx * 2 + 1) * tw as i32 * 128 / w) - 128).clamp(0, (tw as i32 - 1) * 256);
            let (x0, wx) = ((fx >> 8) as usize, (fx & 255) as u32);
            let x1 = (x0 + 1).min(tw - 1);
            let (a, b, cc, d) = (unpack(pixels[y0 * side + x0]), unpack(pixels[y0 * side + x1]), unpack(pixels[y1 * side + x0]), unpack(pixels[y1 * side + x1]));
            let mix = |pa: u32, pb: u32, pc: u32, pd: u32| {
                let top = pa * (256 - wx) + pb * wx;
                let bottom = pc * (256 - wx) + pd * wx;
                (top * (256 - wy) + bottom * wy) >> 16
            };
            let color = mix(a.0, b.0, cc.0, d.0) << 16 | mix(a.1, b.1, cc.1, d.1) << 8 | mix(a.2, b.2, cc.2, d.2);
            c.put(x + dx, row, color);
        }
    }
}

fn day_chip(c: &mut Canvas, x0: i32, w: i32, top: i32, day: u16) {
    if top + crate::chat::DAY_CHIP_ROW < c.y0 || top > c.y0 + c.rows {
        return;
    }
    let mut buffer = [0u8; 10];
    let label = crate::chat::day_chip(day, &mut buffer);
    let chip_w = font::measure(label, META) + 24;
    c.fill_round_rect(x0 + w / 2 - chip_w / 2, top + 14, chip_w, 26, 8, theme().bg_chip);
    centered(c, x0 + w / 2, top + 31, META, theme().text_secondary, label);
}

pub fn message_box(sidebar_w: i32, window_w: i32) -> (i32, i32) {
    (sidebar_w + 12, window_w - sidebar_w - 24)
}

const TEXT_INSET: i32 = 91;

fn send_center(window_w: i32, window_h: i32) -> (i32, i32) {
    (window_w - 38, window_h - INPUT_H / 2)
}

fn input_bar(c: &mut Canvas, x0: i32, chat: &Chat) {
    let y = c.h - INPUT_H;
    c.fill_rect(x0, y, c.w - x0, INPUT_H, theme().bg_sidebar);
    let (box_x, box_w) = message_box(x0, c.w);
    c.fill_round_rect(box_x, y + 6, box_w, 52, 26, theme().input_pill);
    icon_plus(c, x0 + 36, y + INPUT_H / 2, theme().text_secondary);
    icon_smiley(c, x0 + 76, y + INPUT_H / 2, theme().text_secondary, theme().input_pill);

    let baseline = y + INPUT_H / 2 + 5;
    let draft = chat.draft.text();
    let text_x = box_x + TEXT_INSET;
    if chat.recording == Some(chat.selected) {
        font::draw(c, text_x, baseline, INPUT_TEXT, theme().text_secondary, "Gravando... clique no botão para enviar, Esc cancela");
        let (send_x, send_y) = send_center(c.w, c.h);
        icon_send(c, send_x, send_y);
        return;
    }
    if draft.is_empty() {
        font::draw(c, text_x, baseline, INPUT_TEXT, theme().text_secondary, "Digite uma mensagem");
        if chat.focus == Focus::Message && chat.caret_on && chat.window_focused {
            draw_caret(c, text_x, (baseline - 14, 18));
        }
    } else {
        let show_caret = chat.focus == Focus::Message && chat.caret_on && chat.window_focused;
        edit_text(c, text_x, baseline, INPUT_TEXT, draft, chat.message_caret(), box_w - TEXT_INSET - 64, (baseline - 14, 18), show_caret);
    }
    let (send_x, send_y) = send_center(c.w, c.h);
    if draft.is_empty() {
        icon_mic(c, send_x, send_y, theme().text_secondary);
    } else {
        icon_send(c, send_x, send_y);
    }
}

fn pane_hit(x: i32, y: i32, side: i32, window_w: i32, window_h: i32) -> Hit {
    let top = (window_h - 316) / 2 - 12;
    let centers = pane_button_centers(side, window_w);
    if (x - centers[2]).pow(2) + (y - (top + 268)).pow(2) <= 24 * 24 {
        Hit::OpenDialpad
    } else {
        Hit::Nothing
    }
}

pub enum Hit {
    Row(usize),
    Chip(usize),
    SearchBox(i32),
    MessageBox(i32),
    Send,
    EmojiButton,
    Emoji(usize),
    EmojiPanel,
    Conversation,
    Tab(Tab),
    NewChat,
    Menu,
    OpenDialpad,
    Key(char),
    Answer,
    Decline,
    Mute,
    HangUp,
    Call(usize),
    Back,
    Contact(usize),
    SelfChat,
    NumberChat,
    Starred(usize),
    FindOpen,
    ChatMenu,
    HeaderInfo,
    HeaderCall,
    InfoClose,
    InfoRow(usize),
    InfoPanel,
    Find(FindHit),
    ScrollBottom,
    ReplyClose,
    Reaction(usize),
    ReactionMore,
    HoverButton(usize),
    Media(usize),
    Attach,
    Record,
    Story(usize),
    Quote(usize),
    MenuReply,
    MenuCopy,
    MenuForward,
    MenuStar,
    MenuEdit,
    MenuDelete,
    ForwardTo(usize),
    ForwardOutside,
    Nothing,
}

pub fn hit_test(x: i32, y: i32, window_w: i32, window_h: i32, chat: &Chat) -> Hit {
    let side = sidebar_width(window_w);
    if chat.forward_open {
        return forward_hit(x, y, window_w, window_h, chat);
    }
    match chat.call_phase {
        CallPhase::Idle => {}
        CallPhase::Incoming => {
            let inside = |r: (i32, i32, i32, i32)| x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3;
            let (decline, answer) = incoming_buttons(window_w, window_h);
            return if inside(answer) {
                Hit::Answer
            } else if inside(decline) {
                Hit::Decline
            } else {
                Hit::Nothing
            };
        }
        CallPhase::Ended => return Hit::Nothing,
        CallPhase::Ringing | CallPhase::Active => {
            let (mute, end) = call_controls(window_w, window_h);
            let near = |p: (i32, i32)| (x - p.0).pow(2) + (y - p.1).pow(2) <= CALL_CONTROL_R * CALL_CONTROL_R;
            return if near(mute) {
                Hit::Mute
            } else if near(end) {
                Hit::HangUp
            } else {
                Hit::Nothing
            };
        }
    }
    if x < RAIL_W {
        return tab_at(y, window_h).map_or(Hit::Nothing, Hit::Tab);
    }
    if chat.tab == Tab::Calls {
        if chat.dialpad_open {
            if x < side && y < HEADER_H {
                return if x < RAIL_W + 55 { Hit::Back } else { Hit::Nothing };
            }
            let (box_x, box_y, box_w, box_h) = search_box(side);
            if x >= box_x && x < box_x + box_w && y >= box_y && y < box_y + box_h {
                return Hit::SearchBox(x);
            }
            return if x < side { key_at(side, x, y).map_or(Hit::Nothing, Hit::Key) } else { pane_hit(x, y, side, window_w, window_h) };
        }
        if x < side && y < HEADER_H && (x - (side - 87)).abs() < 20 {
            return Hit::OpenDialpad;
        }
        if x < side {
            let mut hit = Hit::Nothing;
            chat.calls_place(|item, top| {
                let top = top - chat.panel_scroll;
                if let CallsItem::Favorite(index) = item {
                    if y >= top && y < top + CALLS_ROW_H && y >= CALLS_VIEW_TOP && x >= side - 130 {
                        hit = Hit::Call(index);
                    }
                }
            });
            if !matches!(hit, Hit::Nothing) {
                return hit;
            }
        } else {
            return pane_hit(x, y, side, window_w, window_h);
        }
    }
    if chat.tab != Tab::Chats {
        let (box_x, box_y, box_w, box_h) = search_box(side);
        let in_box = x >= box_x && x < box_x + box_w && y >= box_y && y < box_y + box_h;
        if chat.tab == Tab::Status && (x - (side - 87)).pow(2) + (y - HEADER_H / 2).pow(2) <= 20 * 20 {
            return Hit::Menu;
        }
        if chat.tab == Tab::Status && x < side && y >= HEADER_H {
            let mut hit = Hit::Nothing;
            chat.status_place(|item, top| {
                let top = top - chat.panel_scroll;
                if let StatusItem::Story(index) = item {
                    if y >= top && y < top + crate::chat::STATUS_ROW_H {
                        hit = Hit::Story(index);
                    }
                }
            });
            return hit;
        }
        return if in_box && chat.tab != Tab::Status { Hit::SearchBox(x) } else { Hit::Nothing };
    }
    if x < side && chat.starred_open {
        if y < HEADER_H {
            return if x < RAIL_W + 55 { Hit::Back } else { Hit::Nothing };
        }
        let row = (y - HEADER_H + chat.panel_scroll) / STARRED_ROW_H;
        return if row >= 0 && (row as usize) < chat.starred_count() { Hit::Starred(row as usize) } else { Hit::Nothing };
    }
    if x < side && chat.new_chat {
        if y < HEADER_H {
            return if x < RAIL_W + 55 { Hit::Back } else { Hit::Nothing };
        }
        let (box_x, box_y, box_w, box_h) = search_box(side);
        if x >= box_x && x < box_x + box_w && y >= box_y && y < box_y + box_h {
            return Hit::SearchBox(x);
        }
        let mut hit = Hit::Nothing;
        chat.contacts_place(|item, top| {
            let top = top - chat.panel_scroll;
            if y >= CALLS_VIEW_TOP && y >= top && y < top + NEW_CHAT_ROW_H {
                match item {
                    ContactsItem::Contact(index) => hit = Hit::Contact(index),
                    ContactsItem::Myself => hit = Hit::SelfChat,
                    ContactsItem::Number => hit = Hit::NumberChat,
                    _ => {}
                }
            }
        });
        return hit;
    }
    if x < side {
        if (x - (side - 39)).pow(2) + (y - HEADER_H / 2).pow(2) <= 20 * 20 {
            return Hit::NewChat;
        }
        if (x - (side - 87)).pow(2) + (y - HEADER_H / 2).pow(2) <= 20 * 20 {
            return Hit::Menu;
        }
        let (box_x, box_y, box_w, box_h) = search_box(side);
        if x >= box_x && x < box_x + box_w && y >= box_y && y < box_y + box_h {
            return Hit::SearchBox(x);
        }
        for (index, (chip_x, chip_y, chip_w, chip_h)) in chip_rects(chat.unread_total()).into_iter().enumerate() {
            if x >= chip_x && x < chip_x + chip_w && y >= chip_y && y < chip_y + chip_h {
                return Hit::Chip(index);
            }
        }
        if y >= LIST_TOP {
            let row = ((y - LIST_TOP + chat.list_scroll) / ROW_H) as usize;
            if row < chat.visible_len {
                return Hit::Row(chat.visible[row] as usize);
            }
        }
        return Hit::Nothing;
    }
    if !chat.open {
        return Hit::Nothing;
    }
    if over_info(chat, x, window_w) {
        if y < HEADER_H {
            return if x < window_w - INFO_W + 60 { Hit::InfoClose } else { Hit::InfoPanel };
        }
        return info_row_at(y).map_or(Hit::InfoPanel, Hit::InfoRow);
    }
    if y < HEADER_H && x < window_w - 230 && x >= side {
        return Hit::HeaderInfo;
    }
    if y < HEADER_H && (x - (window_w - 36)).pow(2) + (y - HEADER_H / 2).pow(2) <= 20 * 20 {
        return Hit::ChatMenu;
    }
    if y < HEADER_H && (x - (window_w - 92)).pow(2) + (y - HEADER_H / 2).pow(2) <= 20 * 20 {
        return Hit::FindOpen;
    }
    if y < HEADER_H && (x - (window_w - 148)).pow(2) + (y - HEADER_H / 2).pow(2) <= 20 * 20 {
        return Hit::HeaderCall;
    }
    if let Some((index, at_x, at_y)) = chat.message_menu {
        let (mx, my, mw, mh) = message_menu_rect(at_x, at_y, window_w, window_h, message_menu_items(chat, index));
        if x >= mx && x < mx + mw && y >= my + 5 && y < my + mh - 5 {
            if y < my + 5 + REACTION_ROW_H {
                let slot = ((x - (mx + 8)) / 28).clamp(0, QUICK_REACTIONS.len() as i32);
                return if slot as usize == QUICK_REACTIONS.len() { Hit::ReactionMore } else { Hit::Reaction(slot as usize) };
            }
            let slot = (y - (my + 5 + REACTION_ROW_H)) / 36;
            return match slot {
                0 => Hit::MenuReply,
                1 => Hit::MenuCopy,
                2 => Hit::MenuForward,
                3 => Hit::MenuStar,
                4 => Hit::MenuEdit,
                _ => Hit::MenuDelete,
            };
        }
    }
    if chat.find_open {
        if let Some(hit) = find_hit(x, y, side, window_w) {
            return Hit::Find(hit);
        }
    }
    if chat.picker_open && in_picker(x, y, window_w, window_h) {
        let (px, py, _, _) = picker_rect(side, window_h);
        let (col, row) = ((x - px - PICKER_PAD) / PICKER_CELL, (y - py - PICKER_PAD) / PICKER_CELL);
        let index = (chat.picker_row + row.max(0) as usize) * PICKER_COLS + col.max(0) as usize;
        let in_grid = x >= px + PICKER_PAD && y >= py + PICKER_PAD && (col as usize) < PICKER_COLS && (row as usize) < PICKER_ROWS;
        return if in_grid && index < font::emoji_total() { Hit::Emoji(index) } else { Hit::EmojiPanel };
    }
    if y >= window_h - INPUT_H {
        let (smiley_x, smiley_y) = (side + 76, window_h - INPUT_H / 2);
        if (x - smiley_x).pow(2) + (y - smiley_y).pow(2) <= 16 * 16 {
            return Hit::EmojiButton;
        }
        if (x - (side + 36)).pow(2) + (y - smiley_y).pow(2) <= 16 * 16 {
            return Hit::Attach;
        }
        let (send_x, send_y) = send_center(window_w, window_h);
        if (x - send_x).pow(2) + (y - send_y).pow(2) <= SEND_RADIUS * SEND_RADIUS {
            return match chat.recording == Some(chat.selected) || chat.draft.text().is_empty() {
                true => Hit::Record,
                false => Hit::Send,
            };
        }
        let (box_x, box_w) = message_box(side, window_w);
        return if x >= box_x && x < box_x + box_w && y >= window_h - INPUT_H + 6 { Hit::MessageBox(x) } else { Hit::Nothing };
    }
    if let Some(index) = hover_button_hit(chat, x, y, window_w) {
        return Hit::HoverButton(index);
    }
    if chat.replying_to().is_some() {
        let (cx, cy) = reply_close_center(window_w, window_h);
        if (x - cx).abs() < 20 && (y - cy).abs() < 20 {
            return Hit::ReplyClose;
        }
    }
    if !chat.at_bottom() {
        let (cx, cy) = scroll_button_center(window_w, window_h - chat.reply_bar_h());
        if (x - cx).pow(2) + (y - cy).pow(2) <= 21 * 21 {
            return Hit::ScrollBottom;
        }
    }
    if y >= HEADER_H {
        if let Some(index) = media_at(chat, x, y, window_w) {
            return Hit::Media(index);
        }
        return quote_at(chat, x, y, window_w).map_or(Hit::Conversation, Hit::Quote);
    }
    Hit::Nothing
}
