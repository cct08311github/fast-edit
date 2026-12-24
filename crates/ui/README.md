# fast-ui

給 Windows 桌面工具用的小型介面元件，淺色、深色與高對比三種配色：

| 元件 | 型別 |
|---|---|
| 按鈕（主要、一般、危險、只有圖示） | `Button` |
| 捲軸（直向、橫向） | `Scrollbar` |
| 輸入框外框 | `Field` |
| 一般清單（單行或兩行） | `List` |
| 指令清單（搜尋列或游標旁浮動清單） | `CommandList`，內部就是 `Field` 加 `List` |
| 工具提示、訊息卡、狀態訊息 | `Tooltip`、`Card`、`Toast` |
| Input methods (IMM32) for self-drawn text | `ime::Ime` |

狀態與排版是純 Rust，每一畫面產生一串簡單圖形；只有 `d2d` 模組呼叫 Windows。除了 `windows`、`windows-numerics` 沒有其他相依套件。

## 最小用法

座標一律是 DIP。元件收 `Event`、回傳發生了什麼、畫到 `Painter`。

```rust,ignore
use fast_ui::{d2d::Renderer, input::Event, paint::{Painter, Rect}, theme::LIGHT, widgets::*};

let renderer = Renderer::new()?;                  // 建一次，裝置遺失後照用
let mut save = Button::new("儲存", ButtonKind::Primary);
save.rect = Rect::new(16.0, 16.0, save.width(&renderer), 28.0);

if save.event(&Event::Up(x, y)) { /* 存檔 */ }

let mut painter = Painter::new(LIGHT, dpi / 96.0, &renderer);
save.paint(&mut painter);
renderer.draw(&render_target, &painter.finish())?; // 在 BeginDraw 與 EndDraw 之間
```

清單的資料留在呼叫端，實作 `Items`（筆數、身分、列內容）：

```rust,ignore
struct Notes(Vec<(u64, String)>);
impl Items for Notes {
    fn count(&self) -> usize { self.0.len() }
    fn id(&self, i: usize) -> u64 { self.0[i].0 }
    fn row(&self, i: usize) -> Row { Row { text: self.0[i].1.clone(), ..Row::default() } }
}

let mut list = List::new("還沒有筆記").with_action("新增筆記");
list.set_rect(rect);
list.update(&notes);                               // 資料一改就呼叫；選取跟著同一個項目走
match list.event(&event, &notes) {
    Some(ListAction::Selected(i)) => { /* 預覽 */ }
    Some(ListAction::Activated(i)) => { /* 開啟 */ }
    Some(ListAction::EmptyAction) => { /* 新增 */ }
    None => {}
}
list.paint(&mut painter, &notes);
```

指令清單用同一個 `Items`：

```rust,ignore
let mut bar = CommandList::with_input("沒有符合的項目", "輸入檔名或指令");
bar.update(&results);
bar.set_rect(place_center(window, 560.0, bar.height(results.count(), 8)));
let edit = bar.edit_rect();                        // EDIT 子視窗放這裡
// 浮動清單：CommandList::new，位置用 place_at_caret；焦點留在原處，只轉送上下鍵、Enter、Tab、Esc。
```

Input methods, for text the program draws itself (a system EDIT control needs none of this). Unlike the widgets, `ime` takes positions in client pixels, as in mouse messages, not DIPs; the process should be per monitor DPI aware.

```rust,ignore
use fast_ui::ime::{Event, Finish, Ime};
thread_local!(static IME: Ime = const { Ime::new() });   // one per window

// First in the window procedure, for every message:
if let Some(reply) = IME.with(|i| i.message(hwnd, msg, wparam, lparam)) {
    for event in reply.events {
        match event {
            Event::Started => {}
            Event::Updated(c) => { /* draw c.text at the caret: c.segments, c.cursor */ }
            Event::Committed(text) => { /* drop the composed text, insert this */ }
            Event::Cancelled => { /* drop the composed text */ }
        }
    }
    return LRESULT(reply.result);
}

IME.with(|i| i.place(hwnd, caret_rect));   // after every drawing

// Before a shortcut, a click, SetFocus, another document or closing. Hold no borrow:
// the result arrives during the call and belongs to the document still shown.
let how = IME.with(|i| i.commit(hwnd));
if !IME.with(Ime::composing) { /* drop the composed text still shown */ }
if how == Finish::GivenUp { /* the result may come late, for this document */ }

// A password field takes the keyboard.
if !IME.with(|i| i.disable(hwnd)) { /* accept no input in the field */ }
/* drop the composed text still shown */
// And gives it up.
if !IME.with(|i| i.enable(hwnd)) { /* only typing without composing is left */ }
```

- Other messages, other `WM_IME_*` included, go to `DefWindowProc`; keep handling `WM_CHAR`.
- Create a system caret on `WM_SETFOCUS` and destroy it on `WM_KILLFOCUS`.
- While composing, ignore `VK_PROCESSKEY`. Do not wait for `WM_KILLFOCUS` to commit.
- `commit`, `cancel`, `disable`, `enable` and `place` can have messages sent to the window during the call.
- A result that cannot be read from the input method is lost.
- Secret fields must not use composition, as the input method may keep what was typed. Disabling applies to the whole window and does not cover the touch keyboard and its predictions, handwriting, the clipboard or programs that watch the keyboard.
- Not covered: reconversion, the Text Services Framework, text layout and clause boundaries.

The gallery has a small text area to try it.

輸入框外框：`Field::new(提示)`，`place` 排版；`editing()` 為真時把 EDIT 放在 `edit_rect()`，否則隱藏；`event` 回傳 `Focus` 時顯示 EDIT 並給焦點。EDIT 的字型與顏色用 `renderer.edit_style(&theme, scale)`。

## 呼叫端負責

- 把滑鼠與鍵盤轉成 `Event`。左鍵按下時 `SetCapture`，`WM_CAPTURECHANGED` 送 `CaptureLost`，`WM_LBUTTONDBLCLK` 送 `DoubleClick`（視窗類別要有 `CS_DBLCLKS`）。
- 鍵盤焦點：用 `next_focus` 處理 Tab 與 Shift+Tab，設定各元件的 `focus`。
- 時間：`Tooltip`、`Toast` 不開計時器，依 `wake()` 喚醒後重畫（`Toast` 另呼叫 `tick`）。
- 高對比：`d2d::system_theme()` 有值時改用它。

## 範例與測試

`cargo run -p fast-ui --example gallery`（Windows）開啟可操作的視窗；加 `--png out.png --theme dark --scale 1.5` 輸出全部狀態的圖。`cargo test -p fast-ui` 在任何平台檢查狀態、位置與對比。

## 限制與不在範圍內

文字輸入與輸入法（交給 Windows 的 EDIT）、選單、切換與核取方塊、分段選擇、進度條、動畫、陰影、UI Automation、右到左版面、多選。EDIT 裡的提示字需要程式的 manifest 要求 common controls 6，顏色由系統決定。
