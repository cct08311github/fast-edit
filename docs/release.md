# 發佈 FastEdit

做法比照 FastPdf：合併到 `main` 後，由 GitHub Actions 發佈通過檢查的同一份檔案，不在自己的電腦打包或上傳。

## 什麼時候會發佈

下列條件都成立才會自動發佈：

1. 提交已進 `main`，而且`ci.yml` 的 `build` 通過（含測試、相依檢查、打包與量測）。
2. `tools/release-notes.md` 的第一行是 `## X.Y.Z`，和程式版本（`Cargo.toml` 的 `[workspace.package]`）相同。後面可以加一個全形空格和標題。
3. 這個版本還沒發佈過。

第一行是 `## 尚未發佈` 時，合併不會發佈任何東西。寫成其他內容，或版本號不一致，打包或檢查就會失敗。

**把第一行改成版本號，就等於決定發佈。** 自動流程不會檢查審查結果，也不知道使用者是否同意，所以要先完成下面的步驟。

## 步驟

1. 完成該版的功能、測試和 Windows 檢查。
2. 依 [AGENTS.md](../AGENTS.md) 完成全版 `ai-review`（含安全審查）並核對收據。
3. 更新程式版本，把 `tools/release-notes.md` 的第一行改成 `## X.Y.Z　標題`，下面寫給使用者看的變更、更新方式和已知限制。這次修改也要在審查與檢查的範圍內。
   發佈的 PR 不可修改 `.github/workflows/`，否則 GitHub 可能拒絕建立版本。流程要改時，先以 `## 尚未發佈` 另外合併。
4. 取得使用者對這個版本的發佈同意，再合併到 `main`。發佈完成前不要再合併其他變更。
5. 發佈後下載一次，核對指紋和來源：

   ```powershell
   Get-FileHash FastEdit-X.Y.Z-win-x64.zip -Algorithm SHA256
   gh attestation verify FastEdit-X.Y.Z-win-x64.zip --repo cct08311github/fast-edit
   ```

6. 開始下一版時，把第一行改回 `## 尚未發佈`。

## 發佈的內容

`FastEdit-X.Y.Z-win-x64.zip` 和 `.zip.sha256`，由 `tools/pack.py` 製作，附 GitHub 的來源證明。檢查時的同一份檔案在成品 `FastEdit-win-x64`。程式沒有數位簽章。

## 失敗時

- 檢查不穩定而失敗時，先查明原因，再重跑失敗的工作。已發佈的版本不會重複發佈。
- 出現「There is a draft」或「The tag … exists」，代表前一次發佈做到一半。先看清楚草稿或 tag 的內容，刪除前要問使用者。
- 已發佈的版本不更換檔案。有問題就修正並發佈新的版本號。

## 這個工具要注意的事

- 下載包會放進 `docs/` 的所有 `.txt`。正式版前先核對內容，移除或改寫「試作版測試說明」。
