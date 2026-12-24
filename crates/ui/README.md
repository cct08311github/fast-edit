# fast-ui

給 Windows 桌面工具用的小型介面元件：捲軸、按鈕、訊息與提示（工具提示、訊息卡、狀態訊息）、指令清單（萬用搜尋列與游標旁的浮動清單）。淺色、深色與高對比三種配色。

狀態與排版是純 Rust，每一畫面產生一串簡單圖形；只有 `d2d` 模組呼叫 Windows。除了 `windows`、`windows-numerics` 沒有其他相依套件。

## 最小用法

```rust,ignore
use fast_ui::{d2d::Renderer, input::Event, paint::{Painter, Rect}, theme::LIGHT, widgets::*};

let renderer = Renderer::new()?;                 // 建一次，裝置遺失後照用
let mut save = Button::new("儲存", ButtonKind::Primary);
save.rect = Rect::new(16.0, 16.0, save.width(&renderer), 28.0);

if save.event(&Event::Up(x, y)) { /* 存檔 */ }   // 座標是 DIP

let mut painter = Painter::new(LIGHT, dpi / 96.0, &renderer);
save.paint(&mut painter);
renderer.draw(&render_target, &painter.finish())?; // 在 BeginDraw 與 EndDraw 之間
```

指令清單：實作 `Items`（筆數、身分、列內容），結果改變時呼叫 `CommandList::update`，選取會跟著同一個項目走。有 `input` 是搜尋列（位置用 `place_center`，EDIT 放在 `edit_rect()`，外觀用 `Renderer::edit_style`）；沒有 `input` 是浮動清單（位置用 `place_at_caret`，焦點留在原處，只轉送上下鍵、Enter、Tab、Esc）。

## 呼叫端負責

- 把滑鼠與鍵盤轉成 `Event`；左鍵按下時 `SetCapture`，收到 `WM_CAPTURECHANGED` 送 `CaptureLost`；`WM_LBUTTONDBLCLK` 當成按下。
- 鍵盤焦點：用 `next_focus` 處理 Tab 與 Shift+Tab，設定 `Focus`。
- 時間：`Tooltip`、`Toast` 不開計時器，依 `wake()` 喚醒後重畫（`Toast` 另呼叫 `tick`）。
- 高對比：`d2d::system_theme()` 有值時改用它。

## 範例與測試

`cargo run -p fast-ui --example gallery`（Windows）開啟可操作的視窗；加 `--png out.png --theme dark --scale 1.5` 輸出全部狀態的圖。`cargo test -p fast-ui` 在任何平台檢查狀態、位置與對比。

## 不在範圍內

文字輸入與輸入法（交給 Windows 的 EDIT）、選單、清單以外的資料表、動畫、陰影、輔助技術（UI Automation）、右到左版面。EDIT 裡的提示字需要程式的 manifest 要求 common controls 6，顏色由系統決定。
