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

狀態與排版是純 Rust，每一畫面產生一串簡單圖形；只有 `d2d` 模組呼叫 Windows。除了 `windows`、`windows-numerics` 沒有其他相依套件。

## 最小用法

座標一律是 DIP。元件收 `Event`、回傳發生了什麼、畫到 `Painter`。清單的 `paint` 需要 `&mut`：它會先跟資料對齊。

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
list.update(&notes);                               // 資料一改就呼叫；選取跟著同一個項目走，捲動位置不亂跳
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

點一下就選定。元件會吞掉雙擊的第二下；呼叫端若在那一下關閉面板，**同一組點擊剩下的 `DoubleClick` 與 `Up` 要由呼叫端吞掉**，不可交給下面的元件（做法見範例視窗）。查詢字串改變、要回到第一筆時，先 `reset` 再 `update`。

輸入框外框：`Field::new(提示)`，`place` 排版；`editing()` 為真時把 EDIT 放在 `edit_rect()`，否則隱藏；`event` 回傳 `Focus` 時顯示 EDIT 並給焦點。EDIT 的字型與顏色用 `renderer.edit_style(&theme, scale, Font::Body)`。

`Field` 不需要拿到內容：設 `filled` 表示有沒有內容；要在 EDIT 隱藏時代為顯示才給 `shown`，或設 `masked` 畫固定個數的圓點。兩者都沒給時 EDIT 保持顯示。

## 敏感內容

- `Row::sensitive`、`Text::sensitive()` 與 `Field::shown` 不進文字快取；鎖定時呼叫 `renderer.clear_cache()`、`toast.hide()`、`tooltip.hide()`。
- 會帶內容的型別，`Debug` 輸出不含內容。
- 「清掉」只代表元件不再保留參照，**不保證從記憶體抹除**。

外部文字不必先處理：雙向控制字元與控制字元會畫成看得見的記號，太長的以省略號結尾。檔名用 `Row::middle` 保留結尾。

## 呼叫端負責

- 把滑鼠與鍵盤轉成 `Event`。左鍵按下時 `SetCapture`，`WM_CAPTURECHANGED` 送 `CaptureLost`，`WM_LBUTTONDBLCLK` 送 `DoubleClick`（視窗類別要有 `CS_DBLCLKS`）。
- 滾輪：`Event::Wheel` 是 `GET_WHEEL_DELTA_WPARAM / 120`，正值和 Windows 一樣表示往開頭捲。清單每格捲幾列設 `wheel = d2d::wheel_step()`。
- 鍵盤焦點：用 `next_focus` 處理 Tab 與 Shift+Tab，設定各元件的 `focus`。按鈕只有在有焦點時接受 Enter、Space。訊息的動作另給快速鍵並呼叫 `take_action`。
- 時間：`Tooltip`、`Toast` 不開計時器，依 `wake(now)` 喚醒後重畫（`Toast` 另呼叫 `tick`）。停留時間可用 `d2d::notification_time()` 設給 `set_stay`。
- 語系：`Renderer::new` 取系統語系，`Renderer::with_locale` 指定。
- 高對比：`d2d::system_theme()` 有值時改用它。

## 範例與測試

`cargo run -p fast-ui --example gallery`（Windows）開啟可操作的視窗；加 `--png out.png --theme dark --scale 1.5 輸出全部狀態的圖（`--theme contrast` 是固定的高對比配色）。`cargo test -p fast-ui` 在任何平台檢查狀態、位置與對比。

## 限制與不在範圍內

多選、可變列高、欄位表頭、橫向捲動、樹狀、UI Automation、零寬字與形似字的辨識。另外也沒有：文字輸入與輸入法（交給 Windows 的 EDIT）、選單、切換與核取方塊、分段選擇、進度條、動畫、陰影、右到左版面。EDIT 裡的提示字需要程式的 manifest 要求 common controls 6，顏色由系統決定。
