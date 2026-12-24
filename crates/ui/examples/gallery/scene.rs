//! One picture of every widget in every state, and of the widgets at work. It is plain
//! Rust, so the contrast test reads the same shapes on any system.
use fast_ui::icons::Icon;
use fast_ui::input::{Event, Key};
use fast_ui::paint::{Font, Painter, Rect, Text};
use fast_ui::theme::{SystemColors, HEIGHT, RADIUS};
use fast_ui::widgets::*;
use std::time::{Duration, Instant};

const WIDTH: f32 = 960.0;
const LEFT: f32 = 24.0;

/// A high contrast scheme made up to stand in for the system's, so that the picture of
/// it is the same on every machine.
pub const CONTRAST: SystemColors =
    SystemColors { window: 0, text: 0xFFFFFF, highlight: 0x1AEBFF, highlight_text: 0, gray_text: 0x3FF23F };

/// Results made up for the gallery.
pub struct Sample(pub Vec<(u64, Row, bool)>);

impl Items for Sample {
    fn count(&self) -> usize {
        self.0.len()
    }
    fn id(&self, i: usize) -> u64 {
        self.0[i].0
    }
    fn row(&self, i: usize) -> Row {
        self.0[i].1.clone()
    }
    fn enabled(&self, i: usize) -> bool {
        self.0[i].2
    }
}

fn entry(id: u64, icon: Icon, text: &str, detail: &str, trailing: &str, matched: &str) -> (u64, Row, bool) {
    let found = text.find(matched).filter(|_| !matched.is_empty()).map(|at| at..at + matched.len());
    let row = Row {
        text: text.into(),
        detail: detail.into(),
        trailing: trailing.into(),
        matched: found.into_iter().collect(),
        icon: Some(icon),
        ..Row::default()
    };
    (id, row, true)
}

pub fn commands() -> Sample {
    let mut list = vec![
        entry(1, Icon::File, "季度會議紀錄", "文件／會議", "", "會議"),
        entry(2, Icon::File, "會議室借用規則", "文件／總務", "", "會議"),
        entry(3, Icon::Plus, "新增會議紀錄", "指令", "Ctrl+Shift+N", "會議"),
        entry(4, Icon::Folder, "歷年會議資料", "資料夾", "", "會議"),
        entry(5, Icon::Search, "在所有檔案中尋找「會議」", "指令", "Ctrl+Shift+F", "會議"),
        entry(6, Icon::Close, "關閉目前的會議頁籤", "目前沒有開啟", "Ctrl+W", "會議"),
    ];
    list[5].2 = false;
    Sample(list)
}

pub fn notes() -> Sample {
    let note = |id, title: &str, first: &str, date: &str| entry(id, Icon::File, title, first, date, "");
    let mut list = vec![
        note(1, "工作日誌", "今天整理了下一季的會議安排。", "12/24"),
        note(2, "採購清單", "筆記本、白板筆、延長線。", "12/22"),
        note(3, "讀書摘記", "先寫結論，再寫理由。", "12/18"),
        note(4, "鎖定的筆記", "內容暫時無法開啟。", "12/02"),
    ];
    list[3].2 = false;
    Sample(list)
}

pub fn people() -> Sample {
    let person = |id, name: &str, role: &str| entry(id, Icon::Person, name, role, "", "王");
    Sample(vec![
        person(1, "王小明", "產品企劃"),
        person(2, "王雅婷", "介面設計"),
        person(3, "王志豪", "系統維運"),
    ])
}

fn label(p: &mut Painter, x: f32, y: f32, w: f32, text: &str) {
    let ink = p.theme.text_dim;
    p.text(Text::new(Rect::new(x, y, w, 20.0), text, Font::Small, ink));
}

fn heading(p: &mut Painter, y: &mut f32, text: &str) {
    let ink = p.theme.text;
    p.text(Text::new(Rect::new(LEFT, *y, WIDTH - 2.0 * LEFT, 24.0), text, Font::Title, ink));
    p.hairline(LEFT, *y + 30.0, WIDTH - 2.0 * LEFT);
    *y += 44.0;
}

/// Puts a button into the state of its column.
fn in_state(mut b: Button, state: usize) -> Button {
    let mid = Event::Move(b.rect.x + b.rect.w / 2.0, b.rect.y + b.rect.h / 2.0);
    match state {
        1 => drop(b.event(&mid)),
        2 => drop(b.event(&Event::Down(b.rect.x + b.rect.w / 2.0, b.rect.y + b.rect.h / 2.0))),
        3 => b.focus = Focus::Keyboard,
        4 => b.disabled = true,
        _ => {}
    }
    b
}

fn buttons(p: &mut Painter, y: &mut f32) {
    heading(p, y, "按鈕");
    let column = |i: usize| LEFT + 120.0 + i as f32 * 150.0;
    for (i, state) in ["一般", "停留", "按下", "鍵盤焦點", "停用"].iter().enumerate() {
        label(p, column(i), *y, 120.0, state);
    }
    *y += 28.0;
    let kinds = [
        ("主要", Button::new("儲存變更", ButtonKind::Primary)),
        ("一般", Button::new("取消", ButtonKind::Normal)),
        ("危險", Button::new("刪除檔案", ButtonKind::Danger).with_icon(Icon::Trash)),
        ("只有圖示", Button::icon_only(Icon::Plus, "新增")),
        ("緊湊", Button::new("套用", ButtonKind::Normal)),
    ];
    for (row, (name, button)) in kinds.into_iter().enumerate() {
        label(p, LEFT, *y + 4.0, 100.0, name);
        let height = if row == 4 { fast_ui::theme::COMPACT } else { HEIGHT };
        for state in 0..5 {
            let mut b = button.clone();
            let w = if b.kind == ButtonKind::Icon { HEIGHT } else { 112.0 };
            b.rect = Rect::new(column(state), *y, w, height);
            in_state(b, state).paint(p);
        }
        *y += 40.0;
    }
    *y += 8.0;
}

fn scrollbars(p: &mut Painter, y: &mut f32) {
    heading(p, y, "捲軸");
    for (i, state) in ["一般", "停留", "拖曳中"].iter().enumerate() {
        let x = LEFT + i as f32 * 300.0;
        label(p, x, *y, 100.0, state);
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let rect = match axis {
                Axis::Vertical => Rect::new(x, *y + 24.0, Scrollbar::WIDTH, 96.0),
                Axis::Horizontal => Rect::new(x + 32.0, *y + 66.0, 200.0, Scrollbar::WIDTH),
            };
            let mut bar = Scrollbar::new(axis);
            bar.rect = rect;
            bar.set_range(1000.0, 300.0);
            bar.scroll_to(200.0);
            let t = bar.thumb().unwrap_or_default();
            let (mx, my) = (t.x + t.w / 2.0, t.y + t.h / 2.0);
            match i {
                1 => drop(bar.event(&Event::Move(mx, my))),
                2 => drop(bar.event(&Event::Down(mx, my))),
                _ => {}
            }
            let track = bar.rect;
            p.fill(track, RADIUS, p.theme.surface);
            bar.paint(p);
        }
    }
    *y += 140.0;
}

fn messages(p: &mut Painter, y: &mut f32, now: Instant) {
    heading(p, y, "工具提示與狀態訊息");
    let mut anchor = Button::icon_only(Icon::Search, "搜尋");
    anchor.rect = Rect::new(LEFT, *y, HEIGHT, HEIGHT);
    in_state(anchor.clone(), 1).paint(p);
    let mut tip = Tooltip::default();
    tip.over(Some((anchor.rect, "萬用搜尋（Ctrl+Shift+P）")), now - Duration::from_secs(1));
    tip.paint(p, Rect::new(0.0, 0.0, WIDTH, *y + 200.0), now);
    for (i, (words, action)) in [("已儲存「工作日誌」", None), ("已刪除 3 個項目", Some("復原"))].iter().enumerate() {
        let mut toast = Toast::default();
        toast.show(words, *action, now);
        toast.place(Rect::new(240.0 + i as f32 * 340.0, *y - 24.0, 340.0, 96.0), &Measurer(p));
        toast.paint(p);
    }
    *y += 80.0;

    heading(p, y, "訊息卡");
    let cards = [
        (CardKind::Info, "有新的版本紀錄", "這份文件在另一台電腦上修改過。", "比較兩個版本後，決定要保留哪一個。"),
        (CardKind::Warning, "磁碟空間不足", "剩下的空間不到 200 MB，自動備份已暫停。", "清出空間後會自動繼續。"),
        (CardKind::Error, "無法儲存檔案", "目前沒有這個資料夾的寫入權限。", "另存到其他位置，或請管理員開放權限。"),
    ];
    let w = (WIDTH - 2.0 * LEFT - 24.0) / 3.0;
    let mut tallest = 0.0f32;
    for (i, (kind, title, reason, next)) in cards.into_iter().enumerate() {
        let actions = vec![Button::new("另存新檔", ButtonKind::Primary), Button::new("稍後", ButtonKind::Normal)];
        let mut card = Card::new(kind, title, reason, next, actions);
        let h = card.place(LEFT + i as f32 * (w + 12.0), *y, w, &Measurer(p));
        card.paint(p);
        tallest = tallest.max(h);
    }
    *y += tallest + 24.0;
}

/// Lets widgets measure with the painter's own measure while it is being painted on.
struct Measurer<'a, 'b>(&'a Painter<'b>);

impl fast_ui::paint::Measure for Measurer<'_, '_> {
    fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.0.measure(text, font, wrap)
    }
}

fn clear_button() -> Button {
    Button::icon_only(Icon::Close, "清除")
}

fn fields(p: &mut Painter, y: &mut f32) {
    heading(p, y, "輸入框外框");
    let states = ["一般", "停留", "焦點", "停用", "錯誤"];
    let mut tallest = 0.0f32;
    for (i, state) in states.iter().enumerate() {
        let x = LEFT + i as f32 * 184.0;
        let mut f = Field::new("例如：工作日誌");
        f.label = (*state).into();
        match i {
            3 => f.disabled = true,
            4 => {
                (f.filled, f.shown) = (true, Some("a/b".into()));
                f.error = Some("名稱不能含有「/」，請改用其他符號。".into());
            }
            _ => {}
        }
        f.focused = i == 2;
        let h = f.place(x, *y, 168.0, &Measurer(p));
        if i == 1 {
            let r = f.box_rect();
            f.event(&Event::Move(r.x + 4.0, r.y + 4.0));
        }
        f.paint(p);
        tallest = tallest.max(h);
    }
    *y += tallest + 16.0;
    // Without a label: an icon before and a button after, at rest, pointed at, held,
    // focused by keyboard, and in a focused field with an error.
    for i in 0..5 {
        let x = LEFT + i as f32 * 184.0;
        let mut f = Field::new("");
        (f.icon, f.button) = (Some(Icon::Search), Some(clear_button()));
        (f.filled, f.shown) = (true, Some("季度報告".into()));
        if i == 4 {
            f.focused = true;
            f.error = Some("找不到符合的檔案。".into());
        }
        f.place(x, *y, 168.0, &Measurer(p));
        let at = f.button.as_ref().map_or_else(Rect::default, |b| b.rect);
        match i {
            1 => drop(f.event(&Event::Move(at.x + 4.0, at.y + 4.0))),
            2 => drop(f.event(&Event::Down(at.x + 4.0, at.y + 4.0))),
            3 => {
                if let Some(b) = &mut f.button {
                    b.focus = Focus::Keyboard;
                }
            }
            _ => {}
        }
        f.paint(p);
    }
    *y += 72.0;
}

fn general(p: &mut Painter, y: &mut f32) {
    heading(p, y, "一般清單：單行、兩行、空清單");
    let items = notes();

    let mut one = List::new("");
    one.set_rect(Rect::new(LEFT, *y, 280.0, 4.0 * HEIGHT));
    one.update(&items);
    one.focus = Focus::Keyboard;
    one.event(&Event::Move(LEFT + 40.0, *y + 1.5 * HEIGHT), &items);
    one.paint(p, &items);

    let mut two = List::two_line("");
    two.set_rect(Rect::new(LEFT + 304.0, *y, 320.0, 3.0 * two.row_height()));
    two.update(&items);
    two.event(&Event::Down(LEFT + 340.0, *y + 1.5 * two.row_height()), &items);
    two.paint(p, &items);

    let none = Sample(vec![]);
    let mut empty = List::new("還沒有任何筆記").with_action("新增筆記");
    empty.set_rect(Rect::new(LEFT + 648.0, *y, WIDTH - 2.0 * LEFT - 648.0, 4.0 * HEIGHT));
    empty.update(&none);
    empty.focus = Focus::Keyboard;
    empty.paint(p, &none);
    *y += 3.0 * two.row_height() + 24.0;
}

/// Names that are long or not what they seem, a secret, and focus with nothing chosen.
fn care(p: &mut Painter, y: &mut f32) {
    heading(p, y, "長檔名、方向控制字元、遮蔽欄位、沒有選取的焦點");
    let file = |id, name: &str, kind: &str| {
        let mut e = entry(id, Icon::File, name, "", kind, "");
        e.1.middle = true;
        e
    };
    let files = Sample(vec![
        file(1, "二〇二六年第四季度跨部門工作會議紀錄與後續追蹤事項彙整（定稿）.docx", "文件"),
        file(2, "帳單\u{202E}fdp.exe", "程式"),
        file(3, "換行\n與定位\t字元.txt", "文字"),
    ]);
    let mut list = List::new("");
    list.set_rect(Rect::new(LEFT, *y, 360.0, 3.0 * HEIGHT));
    list.update(&files);
    list.paint(p, &files);

    let mut secret = Field::new("");
    (secret.label, secret.filled, secret.masked) = ("密碼".into(), true, true);
    secret.button = Some(clear_button());
    secret.place(LEFT + 384.0, *y, 220.0, &Measurer(p));
    secret.paint(p);

    let mut off = notes();
    off.0.iter_mut().for_each(|n| n.2 = false);
    let mut none = List::new("");
    none.set_rect(Rect::new(LEFT + 628.0, *y, WIDTH - 2.0 * LEFT - 628.0, 3.0 * HEIGHT));
    none.update(&off);
    none.focus = Focus::Keyboard;
    none.paint(p, &off);
    *y += 3.0 * HEIGHT + 24.0;
}

fn lists(p: &mut Painter, y: &mut f32) {
    heading(p, y, "指令清單：選取、停留、停用、比對加強、空結果");
    let items = commands();
    let mut list = CommandList::with_input("沒有符合的項目", "輸入檔名或指令");
    list.set_rect(Rect::new(LEFT, *y, 560.0, list.height(items.count(), 8)));
    list.update(&items);
    let r = list.rect();
    // The pointer rests on the third row.
    list.event(&Event::Move(r.x + 40.0, r.bottom() - 4.0 - 3.5 * HEIGHT), &items);
    list.paint(p, &items);

    let none = Sample(vec![]);
    let mut empty = CommandList::with_input("沒有符合的項目", "");
    if let Some(input) = &mut empty.input {
        (input.filled, input.shown) = (true, Some("很長的搜尋字串".repeat(8)));
    }
    empty.set_rect(Rect::new(608.0, *y, WIDTH - LEFT - 608.0, empty.height(0, 8)));
    empty.update(&none);
    empty.paint(p, &none);

    let found = people();
    let mut held = CommandList::new("");
    held.set_rect(Rect::new(608.0, *y + 96.0, WIDTH - LEFT - 608.0, held.height(found.count(), 8)));
    held.update(&found);
    let r = held.rect();
    held.event(&Event::Down(r.x + 40.0, r.y + 4.0 + 1.5 * HEIGHT), &found);
    held.paint(p, &found);
    *y += list.rect().h + 24.0;
}

/// A window with its own background, for the widgets at work.
fn window(p: &mut Painter, y: f32, height: f32) -> Rect {
    let r = Rect::new(LEFT, y, WIDTH - 2.0 * LEFT, height);
    p.fill(r, RADIUS, p.theme.bg);
    p.frame(r, RADIUS, 1.0, p.theme.border);
    r
}

fn text_lines(p: &mut Painter, x: f32, y: f32, lines: &[&str]) {
    let ink = p.theme.text;
    for (i, line) in lines.iter().enumerate() {
        p.text(Text::new(Rect::new(x, y + i as f32 * 24.0, 600.0, 24.0), line, Font::Body, ink));
    }
}

fn at_work(p: &mut Painter, y: &mut f32, now: Instant) {
    heading(p, y, "實際畫面");

    // The command bar over a document.
    let r = window(p, *y, 320.0);
    text_lines(p, r.x + 24.0, r.y + 16.0, &["工作日誌", "今天整理了下一季的會議安排。"]);
    let items = commands();
    let mut bar = CommandList::with_input("沒有符合的項目", "");
    if let Some(input) = &mut bar.input {
        (input.filled, input.shown) = (true, Some("會議".into()));
    }
    bar.set_rect(place_center(r, 560.0, bar.height(items.count(), 7)));
    bar.update(&items);
    bar.paint(p, &items);
    *y += r.h + 16.0;

    // The mention list by the caret.
    let r = window(p, *y, 200.0);
    let typed = "這份草稿請 @王";
    text_lines(p, r.x + 24.0, r.y + 16.0, &["回覆：", typed, "其他內容照原訂時間進行。"]);
    let x = r.x + 24.0 + p.measure(typed, Font::Body, None).0;
    let caret = Rect::new(x, r.y + 42.0, 1.0, 20.0);
    p.mark(caret, 0.0, p.theme.text);
    let items = people();
    let mut mention = CommandList::new("找不到人");
    mention.set_rect(place_at_caret(caret, r, 260.0, mention.height(items.count(), 8)));
    mention.update(&items);
    mention.event(&Event::Key(Key::Down), &items);
    mention.paint(p, &items);
    *y += r.h + 16.0;

    // A message and the status of what was just done.
    let r = window(p, *y, 260.0);
    let actions = vec![Button::new("重新載入", ButtonKind::Primary), Button::new("保留我的版本", ButtonKind::Normal)];
    let mut card = Card::new(
        CardKind::Warning,
        "檔案在別處被修改",
        "「工作日誌」在開啟之後，被另一個程式寫入過。",
        "重新載入會放棄尚未儲存的修改。",
        actions,
    );
    card.place(r.x + 24.0, r.y + 16.0, 480.0, &Measurer(p));
    card.paint(p);
    let mut toast = Toast::default();
    toast.show("已移到資源回收筒", Some("復原"), now);
    toast.place(r, &Measurer(p));
    toast.paint(p);
    *y += r.h;
}

/// Paints the whole sheet and returns its size.
pub fn sheet(p: &mut Painter) -> (f32, f32) {
    let now = Instant::now();
    // Longer than the sheet: the background is painted before its height is known.
    p.fill(Rect::new(0.0, 0.0, WIDTH, 4000.0), 0.0, p.theme.bg);
    let mut y = 16.0;
    buttons(p, &mut y);
    scrollbars(p, &mut y);
    messages(p, &mut y, now);
    fields(p, &mut y);
    general(p, &mut y);
    care(p, &mut y);
    lists(p, &mut y);
    at_work(p, &mut y, now);
    (WIDTH, y + 24.0)
}
