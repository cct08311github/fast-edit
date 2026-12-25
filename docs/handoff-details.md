# 接手須知（細節）

由 [HANDOFF.md](HANDOFF.md) 連到這裡。寫於 2026-12-24，接手後把處理完的項目刪掉。

## 1. 分支與 commit（fast-edit，公開）

| 分支 | 完整 commit | 分出點 | 狀態 |
|---|---|---|---|
| `claude/project-thread-6waowu`（主要開發線，草稿 PR 1） | `984db495969e0049b64b631640e210a2e1fcd024` | main | Windows 檢查全過、量測未達標 0。`aea4af8..984db49`（頁籤第二批修正、授權與「關於」）還沒複查 |
| `wip/core-diff` | `7ff93ce770220f50d9ec3f47008a550eb12fd057` | `f19477d7815d6450efebd1603c29e4ca4444391f` | Fable 已審（提前收尾），3 項必修未修；最後一個提交是審查用的隨機測試，本機通過 |
| `wip/core-table` | `6f067b6ef4b9559eb0198e4d4aad66f1f38a9016` | `f19477d7815d6450efebd1603c29e4ca4444391f` | 功能完成，未審 |
| `wip/core-syntax` | `544a97d6a5118fb16b85294a0906a3e5e9787299` | `f19477d7815d6450efebd1603c29e4ca4444391f` | 功能完成，未審 |
| `wip/core-folding` | `bc8b81f9c3bfdda9d69576f17a05a1bb4296b953` | `b0c07423aaf1b19b6413cb65c35d44d5db3bed57` | 功能完成，未審 |
| `wip/ui-crate` | `149f0b50b861cd978d960ca478e27d1b2d1e1a64` | `a6c47146d9325d37b2c4d643c670b9fb454f06c2` | **只供查歷史，不要接著改**，已由 fast-common 的版本取代 |

- fast-common（公開）：`claude/fast-ui`，`e427e46250297fc8c85bba638f40404439ce7be1`，草稿 PR 4，從 `8d2e342` 分出。
- `wip/` 分支都沒在 Windows 跑過，各只在 Mac 測過核心。

## 2. 做到哪裡
「第 1 步的提交順序」表（`docs/design.md`）共 10 項：**1～4 已完成**（拆出 tab／view、指令表、頁籤列與背景載入、拖曳／釘選／標色／復原已關閉／最近開啟）。**下一個是第 5 項：記憶體與復原的總量上限**（100 個檔案的記憶體；釋放後重讀內容要相同）。之後依序 6～10。

建議順序：先複查 `aea4af8..984db49` → 第 5～10 項 → 第 2 步（編輯器換用 fast-common 的元件與輸入法）→ 第 3～6 步。Issue 5（多人授權的加密檔）與 10（特殊字元）要在第 1 步內修好。Issue 7（超長單行繪製餘裕不足）要在接上語法上色之前改善，目標不可放寬。

## 3. 各 wip 分支的下一步

**文字比對**：沒有找到會遺失內容的反例，但接上畫面前必修：
1. 合併用 64 位元雜湊判定「未改」，輸出前要逐位元組比一次；兩方比對在套用或復原前也要。
2. `ignore_eol` 連「檔尾沒有換行」都忽略，逐段套用會把兩行接在一起。改成只忽略 CRLF／LF 的差別，結果加 `exact` 欄位，只有完全比對的結果才能套用。
3. 比對途中檔案被改沒有訊號，要接受「仍然有效」的檢查，回傳前確認。
其他：SQL 字串內的差異不可被忽略選項藏起來；只有 CR 的檔案要能切行；`Take` 要帶 base 範圍；行數不同的段落要有行配對；降低尖峰記憶體；共用 `BEGIN`／`END` 時的對齊不自然。

**CSV 表格**：審查重點是算錯與默默漏列。空閒機器上重測六欄統計（目標 150 MB/s，高負載時只有 62）與 Big5（`BIG5=1`，範例程式 `table`）。

**語法上色**：23 種語言。待審；隨機切列測試重跑 300 萬輪；重測速度（範例程式 `syntax_speed`，目標 100 MB/s）。已知限制：一般 SQL 不認 MySQL 的 `#`；PL/SQL 行首 `rem`／`prompt` 當 SQL*Plus 指令；JSX、跨行 YAML、Markdown 縮排程式碼不完整；超過 256 單位的鍵不上色；括號配對在快取還沒算到時回 `TooFar`。

**繁簡／全半形搜尋**：只用於尋找，取代預設不可用。重測 2 GB 搜尋（範例程式 `speed`，目標 1 GB/s，優化後未重測）。併入時：`.gitattributes` 兩邊都要保留；重跑 `python3 tools/licences.py`（多兩份資料授權）；`Query` 的 `next`／`prev` 改回傳範圍、`len()` 已移除。版本檔名判斷還沒開始：以最新的 `version-names.json` 案例為準，兩個檔名都沒有版本記號、且差別不只大小寫或全半形時，最多判 `possible`。

**共用元件**：Fable 兩輪已審；最後一批修正（含 `d2d.rs` 的 unsafe 與輸入法模組）未複查；Gemini 未審；`look` 未審。不支援螢幕閱讀器。編輯器改引用 fast-common 後要刪掉 `crates/ui`，不留兩份。PR 4 的 `readers` 紅燈是文字辨識測試 `ContainerTests.Reads(Strict)`，在 `8d2e342` 就失敗，與元件無關。深色的 `edge` 不可放在選取列上，對比只有 2.61。

## 4. 編輯器換用輸入法模組的作法（依兩輪審查定案）
1. `IME` 放在 `APP` 旁的 `thread_local`，不放進 `App`，因為 commit 期間會重入視窗程序。
2. 在 `handle()` 開頭呼叫 `ime.message`，保留 `note_input`／`is_work`／`carry_on`。
3. 事件先進 `thread_local` 佇列再依序套用；拿不到 `App` 就留著並 `PostMessageW(WM_APP)`，不可丟掉。
4. `Updated` 設 `view.comp`；`Committed` 清 `view.comp`、保留 `stats.key_at`、送 `Cmd::Insert(_, EditKind::Single)`；`Cancelled` 清 `view.comp`。
5. 「commit → 清佇列 → 已不在組字就清 `view.comp`」包成一個函式，取代所有呼叫點。
6. `Finish::GivenUp` 時記下目前頁籤，晚到的文字送回那個頁籤。
7. 送出編輯按鍵、切換或關閉頁籤前先做第 5 點，期間不可持有 `App`。
8. 繪製後呼叫 `ime.place(h, RECT{x, y, x+2, y+lh})`；`CreateCaret`／`DestroyCaret` 保留。
9. `opening.rs` 的「組字中不搶畫面」照舊看 `view.comp`。最後刪掉舊的四個 `WM_IME_*` 分支與輔助函式。

## 5. 建置與測試
- Rust 1.97.0（見 `rust-toolchain.toml`）。`crates/core` 可在任何平台測；`crates/app` 只能在 Windows 執行，其他平台只能做型別檢查。
```
cargo test --locked --release -p fastedit-core
cargo test --locked --release -p fast-ui
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets --features bench
python3 tools/licences.py --check
python3 -m unittest discover -s tools
git diff --check
```
- Windows 上：`tools/test-with-share.ps1`（會建立並移除暫時的分享與磁碟機代號，需系統管理員權限）。
- fast-common 另外要過 `cargo fmt --check` 與 `cargo clippy --locked --workspace --all-targets -- -D warnings`。

## 6. 不可違反的規則
- 不遺失內容優先於一切：不鎖檔；沒動過的內容逐位元組相同；存檔失敗或中斷時原檔完整。
- 不連網、不執行檔案內容、只載入 System32 的元件；`crates/core` 禁用 unsafe。不做外掛、FTP、執行 SQL、剪貼簿記錄。
- 畫面執行緒不讀檔、不長時間運算；背景結果附頁籤編號與版本，過期就丟。
- 每個功能只在指令表定義一次；同一件事只寫一次。
- 速度目標不可放寬：200 個頁籤還原 0.5 秒內、按鍵 99% 在 16 毫秒內、單次停頓 50 毫秒內、2 GB 檔記憶體 150 MB 內。
- 合併到 main 須經 PR 並由使用者同意。正式版前要 Fable 與 Gemini 各自完整審查（含安全）。
- 累積到功能完整（1.0）才請使用者測，中間版本不請測。
- 兩個儲存庫都公開：程式、註解、提交、PR、測試資料、截圖都不可有公司名稱、個人資料或私人專案的名稱與資訊；未修好的安全弱點不公開寫可利用的細節；測試資料一律自造；提交信箱用 noreply。
- 已推送的歷史不改寫、不強制推送。新增或改相依套件後要重跑 `licences.py`。

## 7. CI 注意事項
- job 名稱 `engine`、`supply-chain`、`build` 不可更改（main 的保護規則會用到）。
- 只有 PR 和 main 會觸發，`wip/` 分支不會跑。每次約 10 分鐘，成組再推，節省用量。
- `measure` 會把數字放進成品 `measurements`，要看「未達標或未完成的項目」是不是 0，不能只看綠燈；介面截圖在 `ui-gallery`，要實際打開看。
- 失敗先找根本原因，不跳過測試、不放寬斷言。
- 雲端機器的數字不等於使用者電腦；多個編譯同時跑時的本機速度數字不可靠。

## 8. 實機確認清單（1.0 時一起測）
注音／倉頡／拼音的選字視窗位置與不重複字；搜尋框內用注音；打字到一半切換或關閉頁籤、Alt+Tab、Ctrl+S、Ctrl+Z；Win+. 表情；密碼欄位停用輸入法；從網路磁碟機與 UNC 開同一檔；拖曳頁籤。
