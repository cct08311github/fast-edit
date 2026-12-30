# 接手須知（細節）

由 [HANDOFF.md](HANDOFF.md) 連到這裡。更新於 2026-12-29。後續請保留未完成的檢查與審查範圍。

## 1. 分支與 commit（fast-edit，公開）

| 分支 | 完整 commit | 分出點 | 狀態 |
|---|---|---|---|
| 第 0、1 步的[整合 PR #1](https://github.com/cct08311github/fast-edit/pull/1) | 見 PR 的提交紀錄 | main | 合併後從最新 `origin/main` 開新分支。驗證結果見 [HANDOFF.md](HANDOFF.md) |
| `wip/core-diff` | `7ff93ce770220f50d9ec3f47008a550eb12fd057` | `f19477d7815d6450efebd1603c29e4ca4444391f` | Fable 已審（提前收尾），3 項必修未修；最後一個提交是審查用的隨機測試，本機通過 |
| `wip/core-table` | `6f067b6ef4b9559eb0198e4d4aad66f1f38a9016` | `f19477d7815d6450efebd1603c29e4ca4444391f` | 功能完成，未審 |
| `wip/core-syntax` | `544a97d6a5118fb16b85294a0906a3e5e9787299` | `f19477d7815d6450efebd1603c29e4ca4444391f` | 功能完成，未審 |
| `wip/core-folding` | `bc8b81f9c3bfdda9d69576f17a05a1bb4296b953` | `b0c07423aaf1b19b6413cb65c35d44d5db3bed57` | 功能完成，未審 |
| `wip/ui-crate` | `149f0b50b861cd978d960ca478e27d1b2d1e1a64` | `a6c47146d9325d37b2c4d643c670b9fb454f06c2` | **只供查歷史，不要接著改**，已由 fast-common 的版本取代 |

- fast-common 的畫面元件由 [PR #4](https://github.com/cct08311github/fast-common/pull/4)（`e427e46250297fc8c85bba638f40404439ce7be1`）合併至當時的整合分支，合併提交為 `be90ddb`。採用前仍要查該庫最新的全版審查結果。
- 2026-12-27 核對 fast-common 草稿 PR 1（`e7a3eed`）與 PR 4。兩邊的 Rust、C# 檢查通過，`readers` 仍失敗。PR 1 的 Rust 收件介面沒有改變。
- `wip/` 分支都沒在 Windows 跑過，各只在 Mac 測過核心。

## 2. 第 1 步的驗證與限制

以下是 [第 1 步](design.md#第-1-步的提交順序) 實作與複驗時用到的資訊。最新狀態見 [HANDOFF.md](HANDOFF.md)，逐次驗證紀錄見 [step1-history.md](step1-history.md)。舊版能否讀取新增欄位沒有保證，請勿用舊程式覆蓋新版工作階段。

- 回收只動可重建的內容。百檔測試使用 100 個各 3 MiB 加 37 位元組的檔案，包含無效位元組和不整頁的結尾。檢查實際釋放、逐份重讀及逐位元組相同。復原和重做一起計算，整批修改無法復原就不套用。
- 只有最後成功寫入並記入工作階段的草稿可供還原。大檔副本上限 1 TiB，每份差異新增內容至 512 MiB、262,144 段。草稿輪替前確認舊版是否仍需保留。`previous_backup` 只觸發額外檢查，不可用來開檔。停用備份時，舊記錄的轉碼不能當成磁碟上的編碼。測試包含 100 次隨機強制結束、寫滿錯誤注入、加密變更與損壞後還原。突然斷電、程式異常中止或系統強制登出時，最後成功備份後的輸入仍可能遺失。正常結束會再核對目前版本、草稿與工作階段，無法保護的修改逐頁詢問。啟動時無法讀取設定則保留舊紀錄，暫停自動寫入。
- 共用通訊用 Cargo 鎖定的版本。規格 270 份樣本、50 程序並行、不同權限、逾時與同機 SMB 有測試。無人確認的移動限直接對應的本機一般檔案，最多 128 段，整批保留控制代碼至 16,384 個。超出、重導向、使用中或不確定時保留原路徑。跨磁碟區用自造識別碼測試。
- 僅限本機原資料夾內改名，變更 Windows 唯讀屬性也限本機。移到新視窗只接受已儲存且可核對的本機檔案，獨立視窗不讀寫主要工作階段和草稿。[#16](https://github.com/cct08311github/fast-edit/issues/16) 的移交期限為 30 秒，逾時或核對失敗就保留原頁籤。新視窗可能已開啟，已經操作過的內容也保留。手動匯出只帶檔案與位置等資訊，不含修改、備份、最近清單或暫時檔。
- 編碼測試包括所有 Unicode 純量與多位元組邊界。長行每 16 KiB 記錄 1 byte 邊界。Mac 上 16 MiB 合成檔暖快取微測，Big5 建索引增加約 1%～3.4%，Shift-JIS 連續雙位元組增加 11.9%。這組成本應另在 Windows 實檔複測。
- 量測版從 `b997cf7` 起，對每次輸入同時檢查逐鍵和各畫面第一鍵的 p99，兩者都從送出前開始。建立本機副本到跳至中段也檢查 50 ms。`6d3953f` 補核對實際文件、測試檔行首位元組位置、游標行可見及最後版本。`07b16ef` 起定位須顯示游標行，跳尾另核對檔案長度與游標位置。200 份輸入測試檔以外，先前共用測試的頁籤也留在視窗。還原測試獨立使用 200 頁。
- 1.0 的資料還原與存檔中斷驗證依[實機確認清單](實機確認清單.md)執行。程序強制結束和模擬寫滿不能替代實機結果。

### 失敗紀錄與後續複驗

下表記錄各提交當時的結果。後續有重開的議題以各自的驗證記錄與目前狀態為準。

| 版本與現象 | 後續 |
|---|---|
| `1b0bdaf` 截短測試 1 項失敗，未量測 | `0d97294` 先完成索引再截短，確認第二階段讀取失敗時文件不變。 |
| `6cdb37b` Windows 6 項失敗，未量測 | `5b766ba` 處理固定目錄與改名間的共用衝突，保留父目錄與目的名稱檢查。 |
| `25e5e20` 臨時設定檔建立失敗，未量測 | `22a14a1` 由隔離帳號首次登入初始化。後續確認兩人可讀及清理成功。 |
| `fd7c021`、`fe70973` 正式版匯入檢查失敗，未量測 | `e3395d6` 改用 Windows Runtime 和既有的識別碼介面。`7197896` 統一開檔與存檔的分段指紋，`tools/check_exe.py` 與接手前完全相同。 |
| `22a14a1`、`60fa467`、`64048f6` 的 2 GB UTF-8 跳尾 160.4／372.3／378.6 ms，超過 100 ms | `356d3f1` 只對已核對的前景固定磁碟大檔預讀末頁，當次 UTF-8／Big5 為 3.0／4.4 ms。 |
| `0147178`、`1087beb` 百檔停頓 96.5／277.0 ms，後者有 276.5 ms 在 Direct2D 顯示 | 分開處理檔案釋放、限制每輪背景回呼、量到新畫面才結束。兩百檔開啟亦檢查 50 ms，`6617544` 改成同批次共用檔名查找表。繼續看逐次報告，無法排除雲端顯示停頓再發。 |
| `c69385d` 跳尾 362.8 ms、百檔停頓 164.2 ms，其中顯示 163.7 ms | `358f4b8` 將末頁排入分頁讀取器，行號掃描被阻擋時仍可讀到。當次跳尾 4.0 ms、百檔停頓 22.8 ms。`816f061` 起量測取樣失敗不能當成零用量。畫面執行緒時間、程序分頁錯誤、工作集變化與同期完成掃描量分開列，無法從時間重疊斷定等待原因。 |
| `07b16ef` 三台一台建立副本至跳到中段最長停頓 82.6 ms | `37efdc4` 副本及備份共用讀取流程，與索引都改為 1 MiB 一批。保留每 64 MiB 同步與原有測試負載，三台各繪製 2,461～2,488 次。副本區間最長 13.1 ms，全部停頓最長 48.1 ms，15 次跳尾最慢 35.5 ms。每台 77 項達標，未達或未完成 0。[#4](https://github.com/cct08311github/fast-edit/issues/4) 曾重開，複驗後結案。 |
| `d6e14bf` 三台中一台建立 2 GB 副本至跳中段時停頓 212.2 ms，副本寫至 64 MiB，狀態列區段 211.0 ms | [#23](https://github.com/cct08311github/fast-edit/issues/23) 曾重開，另兩台同項 23.6、25.8 ms。[複驗提交 `ca7ec5b`](https://github.com/cct08311github/fast-edit/actions/runs/52054656420) 三台同項各 9.2、9.9、9.2 ms，各 105 項通過，據此[結案](https://github.com/cct08311github/fast-edit/issues/23#issuecomment-8111773009)。單憑處理器時間、分頁與寫入進度不能判斷起因。保留每 64 MiB 同步、繪製及量測節奏。重用上個畫面的短標籤排版，最多 256 項，每項最多 512 個 UTF-8 位元組，文字或大小不同就重排，換字型清除。 |
| 新增的快取頁面變動測試在修正前失敗 | `49d35a1` 先比對才發布，另測取消、容量不足和重試。`19edb05` 把讀取不完整與大型檔唯讀檢視分開。 |
| 輸入法一次交付多段結果，不能用整批的版本變動證明每段成功 | `c375083` 逐段核對同一文件與排隊狀態，用隔離視窗測試同步回呼。共用模組接手時保留這些案例。 |

`7a55290` 與 `682482a` 分別核對兩層私用目錄及當機記錄。清理只依核對過的控制代碼進行，舊 `crash.txt` 只新建第一份。已有同名檔就保留，寫入中斷留下的記錄也不覆寫。

`b997cf7` 單機 Windows 副本至中段停頓 12.9 ms，中段逐鍵 p99 2.2 ms，最慢 3.3 ms。`6d3953f` 首次用同一建置在三部 Windows 各量 77 項，未達標或未完成皆 0。15 次跳尾最慢 40.1 ms，單次停頓最大 44.6 ms。該版把超長行打字的 p99 22.3～37.5 ms 另列，未計入當時的報告總數，超過 16 毫秒目標。

現行量測把[#7](https://github.com/cct08311github/fast-edit/issues/7) 超長單行檔和[#32](https://github.com/cct08311github/fast-edit/issues/32) 一般記錄檔都列入總數。各以大視窗輸入 200 鍵，從送出按鍵到繪圖指令完成的 p99 和打字畫面時間的 p99 都須在 16 毫秒內。任一台超過即須查明，保留原始結果。

[#7 的早期記錄](https://github.com/cct08311github/fast-edit/actions/runs/52276944776)中，第一台使用軟體繪圖，送出按鍵起算的 p99 為 16.9 毫秒。同一建置換處理器重測為 5.4 毫秒，超時原因仍未證實。[`b6cd62f` 的三台複驗](https://github.com/cct08311github/fast-edit/actions/runs/52486380372)都在 16 毫秒內。後續每台仍要逐項核對。另依 [#25 的重開條件](HANDOFF.md#未解決與待確認)檢查大量開檔、還原、重讀及畫面更新。

其他本機修正包括保留的格式位元改用延伸欄位，以及獨立回收測試改連結 Cargo 的測試函式庫後 100 輪通過。不要改用正式版的 panic-abort 函式庫。

#22 的本機日誌自 `b014f63` 起用獨立程序驗證開檔失敗、寫滿錯誤注入與未存檔標記、背景寫入失敗、重複 Rust 當機及私用路徑保護。`d6e14bf` 起以兩個自訂 Windows 例外測試舊處理常式可先繼續、再次接手並結束。例外處理只等待有限時間。`2477636` 確認延遲回覆與競爭通知不會互相取走訊號。兩個執行緒同時收到原生例外尚未實測。額外測試涵蓋日誌已滿、檔頭不完整、占用、重複讀取警示及搜尋期間改動文件。日誌寫滿、同時發生多個例外或程式立即終止時仍可能缺少紀錄。取用方式與欄位見[診斷日誌](診斷日誌.txt)。

## 3. 各 wip 分支的下一步

**文字比對**：沒有找到會遺失內容的反例，但接上畫面前必修：
1. 合併用 64 位元雜湊判定「未改」，輸出前要逐位元組比一次；兩方比對在套用或復原前也要。
2. `ignore_eol` 連「檔尾沒有換行」都忽略，逐段套用會把兩行接在一起。改成只忽略 CRLF／LF 的差別，結果加 `exact` 欄位，只有完全比對的結果才能套用。
3. 比對途中檔案被改沒有訊號，要接受「仍然有效」的檢查，回傳前確認。
其他：SQL 字串內的差異不可被忽略選項藏起來；只有 CR 的檔案要能切行；`Take` 要帶 base 範圍；行數不同的段落要有行配對；降低尖峰記憶體；共用 `BEGIN`／`END` 時的對齊不自然。

**CSV 表格**：審查重點是算錯與默默漏列。空閒機器上重測六欄統計（目標 150 MB/s，高負載時只有 62）與 Big5（`BIG5=1`，範例程式 `table`）。

**語法上色**：23 種語言。待審；隨機切列測試重跑 300 萬輪；重測速度（範例程式 `syntax_speed`，目標 100 MB/s）。已知限制：一般 SQL 不認 MySQL 的 `#`；PL/SQL 行首 `rem`／`prompt` 當 SQL*Plus 指令；JSX、跨行 YAML、Markdown 縮排程式碼不完整；超過 256 單位的鍵不上色；括號配對在快取還沒算到時回 `TooFar`。

**繁簡／全半形搜尋**：只用於尋找，取代預設不可用。重測 2 GB 搜尋（範例程式 `speed`，目標 1 GB/s，優化後未重測）。併入時：`.gitattributes` 兩邊都要保留；重跑 `python3 tools/licences.py`（多兩份資料授權）；`Query` 的 `next`／`prev` 改回傳範圍、`len()` 已移除。第 5 步的版本檔名判斷尚未實作。依[判定順序和補充案例](工作情境驗收.md#版本檔名)核對 `version-names.json`。主名不同時若無符合規則的中間版本記號，判 `different`。

**共用元件（2026-12-27 紀錄）**：Fable 兩輪已審；最後一批修正（含 `d2d.rs` 的 unsafe 與輸入法模組）未複查；Gemini 未審；`look` 未審。不支援螢幕閱讀器。編輯器改引用 fast-common 後要刪掉 `crates/ui`，不留兩份。PR 4 的 `readers` 紅燈是文字辨識測試 `ContainerTests.Reads(Strict)`，在 `8d2e342` 就失敗，與元件無關。深色的 `edge` 不可放在選取列上，對比只有 2.61。

## 4. 編輯器換用共用元件與輸入法模組
先核對 fast-common 定案版的修正複查、全版審查及交接紀錄。第 3 節是當時的狀態。用同一個完整提交釘選相依項目，核對 Cargo.lock、授權清單及兩種功能組合的相依檢查。逐一比對替換前的動作、焦點、鍵盤、縮放、淺色與深色圖庫及輸入法。確認沒有引用且取得移除同意後，才移除 `crates/ui`，再驗收 Windows 版本和整合結果。

輸入法依下列順序接入。
1. `IME` 放在 `APP` 旁的 `thread_local`，不放進 `App`，因為 commit 期間會重入視窗程序。
2. 在 `handle()` 開頭呼叫 `ime.message`，保留 `note_input`／`is_work`／`carry_on`。
3. 事件先進 `thread_local` 佇列再依序套用；拿不到 `App` 就留著並 `PostMessageW(WM_APP)`，不可丟掉。
4. `Updated` 設 `view.comp`。`Committed` 清 `view.comp`，送 `Cmd::Insert(_, EditKind::Single)`，逐段確認送達同一份文件及排隊狀態。`Cancelled` 清 `view.comp`。輸入反應時間只在量測版核對，依文件版本與完成畫面的時間計算。
5. 「commit → 清佇列 → 已不在組字就清 `view.comp`」包成一個函式，取代所有呼叫點。
6. `Finish::GivenUp` 時保留這次組字的頁籤識別碼、文件實例與版本。晚到的文字依原順序送回相同且仍可編輯的文件，逐段核對上一段套用後的版本。不得改送目前頁籤。原頁籤已關閉、文件重載、版本不符或不可編輯時，把尚未送達的文字交給輸入搶救流程並提示。搶救未完成前保留佇列，避免遺失或重複插入。
7. 送出編輯按鍵、切換或關閉頁籤前先做第 5 點，期間不可持有 `App`。
8. 繪製後呼叫 `ime.place(h, RECT{x, y, x+2, y+lh})`；`CreateCaret`／`DestroyCaret` 保留。
9. `opening.rs` 的「組字中不搶畫面」照舊看 `view.comp`。最後刪掉舊的四個 `WM_IME_*` 分支與輔助函式。

## 5. 建置與測試

Rust 1.97.0，版本見 `rust-toolchain.toml`。Mac 可跑核心、元件和應用程式的跨平台測試。Win32 視窗、檔案系統、程序間通訊與量測以 Windows CI 為準。Mac 的工具和暫存檔放在專案內已忽略的 `.work/`。下列為驗證指令，最後一項需已備妥 cargo-deny。

```sh
FASTEDIT_EDITS=300000 FASTEDIT_ROUNDS=20000 cargo test --locked --release -p fastedit-core
FASTEDIT_EDITS=300000 FASTEDIT_ROUNDS=20000 cargo test --locked --release -p fastedit-core --features bench
cargo test --locked --release -p fast-ui
cargo test --locked --release -p fastedit
FASTEDIT_EDITS=1000000 FASTEDIT_ROUNDS=100000 cargo test --locked --release --workspace --all-features
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets --features bench
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets --features efs-ci
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets --features test-hooks
cargo check --locked --target x86_64-pc-windows-msvc -p fastedit --all-targets --all-features
python3 tools/licences.py --check
python3 -m unittest discover -s tools
git diff --check
cargo deny --locked check
cargo deny --locked --all-features check
```

- 以上五組 Windows 型別檢查也用相同參數執行 `cargo clippy`。修正或更新依賴前，分清原有警告與新增警告。
- Windows CI 用 `tools/test-with-share.ps1` 在測試機建立與清理僅限測試帳號的暫時分享及對應磁碟機，並測試鎖定的共用管道。`tools/test-efs-users.ps1` 只在經授權的一次性 GitHub 託管 Windows 環境執行。兩個身分先後核對自造檔案，臨時帳號、測試檔及設定檔都要清除，不能匯出私鑰。
- 正式版和量測版各自建置，正式版須通過 `python tools/check_exe.py target/release/fastedit.exe`。量測版另須通過 `python tools/check_exe.py --bench target/fastedit-bench.exe`。兩者都檢查必要的防護、匯入與測試專用標記。已知網路程式庫名稱只查 ASCII 與 UTF-16LE 明文，無法單靠這項檢查確認執行時的行為。
- 普通版視窗移交只在授權的一次性隔離環境執行，明確設定 `FASTEDIT_TRANSFER_ISOLATED=1`。在 GitHub Actions 還要由執行環境提供 `FASTEDIT_TRANSFER_RUNNER`，確認為 `github-hosted`。另跑 `test-hooks` 隔離版，兩版均需通過。
- `tools/bench-ci.ps1` 限 GitHub 託管的 Windows 量測機。由工作流程提供 `FASTEDIT_BENCH_ISOLATED=1` 及實際的 `FASTEDIT_BENCH_RUNNER`。不在個人桌面模擬託管機。
- fast-common 另外要過 `cargo fmt --check` 與 `cargo clippy --locked --workspace --all-targets -- -D warnings`。

## 6. 不可違反的規則
- 不遺失內容優先於一切：不鎖檔；沒動過的內容逐位元組相同；存檔失敗或中斷時原檔完整。
- 不連網、不執行檔案內容、只載入 System32 的元件；`crates/core` 禁用 unsafe。不做外掛、FTP、執行 SQL、剪貼簿記錄。
- 畫面執行緒不讀檔、不長時間運算；背景結果附頁籤編號與版本，過期就丟。
- 每個功能只在指令表定義一次；同一件事只寫一次。
- 速度目標不可放寬：200 個頁籤還原 0.5 秒內、按鍵 99% 在 16 毫秒內、單次停頓 50 毫秒內、2 GB 檔記憶體 150 MB 內。
- FastEdit 的獨立審查、驗收、PR 合併和正式版規則見 [交接文件](HANDOFF.md) 開頭。送審凍結期間若用量達 98% 而須在合併前交棒，停止開新工作，依 [AGENTS.md](../AGENTS.md) 先解除凍結。交接列明已驗、未驗及新提交須重新驗收與送審，改回「可接手」後推送。
- 累積到功能完整（1.0）才請使用者測，中間版本不請測。
- 兩個儲存庫都公開：程式、註解、提交、PR、測試資料、截圖都不可有公司名稱、個人資料或私人專案的名稱與資訊；未修好的安全弱點不公開寫可利用的細節；測試資料一律自造；提交信箱用 noreply。
- 已推送的歷史不改寫、不強制推送。新增或改相依套件後要重跑 `licences.py`。

## 7. CI 注意事項
- job 名稱 `engine`、`supply-chain`、`build` 不可更改（main 的保護規則會用到）。
- `windows-tests` 先跑主程式、共用路徑、管道和雙使用者 EFS。建置工作 `package` 先確認測試及相依檢查成功，再從同一提交建置正式版與量測版，驗證元件和圖庫。兩份工作分別限 30 分鐘。若要重跑，整批重跑並核對同一次建置上傳及三台下載的摘要，不混用前次產物。
- PR、main 和 `ci.yml` 的 `push` 清單列出的分支會觸發，`wip/` 分支不會跑；沒開 PR 時的做法見 [AGENTS.md](../AGENTS.md)。成組再推，節省用量。
- 合併前由負責合併的人核對同一提交的全部檢查與三份量測，將結果記在 PR。必要檢查 `build` 彙整五項工作，重讀三台報告、截圖與摘要，核對提交、執行編號、嘗試次數、機號及兩版執行檔的 SHA-256。每台完整量測須有 110 項達標、未量測及未達標各 0 項。仍要人工驗收畫面與實機。缺報告、未通過或無法確認都不可合併。
- `measure` 由三台 Windows 下載同一建置，先核對下載摘要一致。逐份看 `measurements-1`、`measurements-2`、`measurements-3` 的「未達標或未完成的項目」是否都是 0，再搜尋「未量測」，每一項都要核對原因；再核對兩種大視窗的打字數據、是否漏畫及重讀結果，依 [#25 的重開條件](HANDOFF.md#未解決與待確認)處理。打開 `ui-gallery` 和各份報告的截圖核對畫面。
- 失敗先找根本原因，不跳過測試、不放寬斷言。
- 雲端機器的數字不等於使用者電腦；多個編譯同時跑時的本機速度數字不可靠。

## 8. 實機確認清單（1.0 時一起測）
項目、做法與判準統一維護在[實機確認清單](實機確認清單.md)。
