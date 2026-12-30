"""Bind each full-scale Windows measurement to one build and check all three."""
import hashlib
import json
import os
from decimal import Decimal
from pathlib import Path
import re
import sys

SHOTS = ("window", "tabs", "planted", "planted-dialog", "after-bench")
RUNS = (1, 2, 3)
TARGETS = 110
DRAWING = "軟體與顯示卡繪圖比較（2560×1360）"


def catalog():
    """Full-scale targets, independent of the report being checked."""
    def limit(name, maximum, unit="毫秒"):
        return f"{name}：{{value}} {unit}（目標 {maximum} 以內）"

    def typing(where):
        return [limit(where + "輸入 1,000 鍵，99% 的反應時間（{frames} 個畫面）", 16),
                limit(where + "逐鍵反應時間（送出至繪圖指令完成，1,000 鍵，99%）", 16),
                limit(where + "逐鍵最長停頓（送出至繪圖指令完成）", 50), limit("輸入期間畫面最長停頓", 50)]

    jumps = [limit("跳到檔尾", 100), limit("畫面最長停頓（跳尾、建立行號、隨機跳 59 處）", 50),
             limit("記憶體", 150, "MiB")]
    opening = [limit("第一個畫面，盡量清除快取後，3 次中位數", 300),
               limit("第一個畫面，已有快取，10 次中位數", 100), *jumps]
    groups = {}
    for name, hits in (("UTF-8", 4240), ("Big5", 4600)):
        items = opening.copy()
        for query, count in (("不存在的字串", 0), ("elapsed=8999ms", hits)):
            title = f"搜尋「{query}」並數完全檔"
            items.extend([f"{title}，3 次筆數都是 {count}", limit(title + "，3 次中位數", 1000)])
        if name == "UTF-8":
            items.extend([limit("建立本機副本至跳到中段的畫面最長停頓", 50), *typing("檔案中段"),
                          limit("縮放一次的停頓（10 次最長）", 50)])
        groups[name + " 記錄檔，2.00 GB", ""] = items
    groups["UTF-16 記錄檔，1.00 GB", ""] = opening
    groups["超長單行檔，513.1 MB", ""] = opening
    enlarged = "視窗已放大到指定大小"
    groups["超長單行檔，大視窗（2560×1360）", ""] = [enlarged, *jumps]
    groups["與其他程式共用檔案", ""] = [
        row for action in ("新增內容", "截短", "輪替")
        for row in ("開著檔案時，其他程式可以" + action, limit("偵測到" + action, 2, "秒"))]
    pause = limit("開啟期間畫面最長停頓", 50)
    groups["200 個頁籤", ""] = [
        pause, limit("閒置 5 秒內的重畫次數", 20, "次"), limit("閒置時的執行緒數", 40, "條"),
        limit("切換頁籤到畫面完成，40 次中最長", 50), limit("捲動期間畫面最長停頓", 50),
        *typing("200 個頁籤時"), "打字與捲動時頁籤列沒有重新排版"]
    groups["100 個檔案的記憶體，每個 3145765 位元組", ""] = [
        pause, "背景頁籤已釋放 {parked} 份內容，與暫放的 {parked} 份相符",
        "逐位元組核對 100 份內容，切回時自動重讀 {reloaded} 份",
        limit("開啟與逐次切換完成後的常駐內容最大值", 64, "MiB"), limit("切換與重讀期間畫面最長停頓", 50)]
    groups["從磁碟還原 200 個頁籤", ""] = [
        limit("還原期間畫面最長停頓", 50), "已依設定檔關閉最近開啟紀錄", "全部頁籤順序正確且前景頁籤可見",
        "前景內容與選取位置正確", "背景頁籤未讀檔 199 份，共 199 份", "量測頁籤已清理",
        limit("讀取工作階段至全部頁籤排版及前景檔案首個完整畫面", 500)]
    groups["存檔", ""] = ["測試檔已有自己的存取權限", "內容正確", "建立時間與屬性不變", "存取權限不變", "沒有留下暫存檔"]
    groups["顯示卡切換", ""] = [
        limit("背景準備期間畫面最長停頓", 50), limit("換的那一刻到之後 1 秒，畫面最長停頓", 50), "已換成顯示卡繪圖"]
    for kind in ("超長單行檔", "一般記錄檔"):
        for device in ("軟體", "顯示卡"):
            groups[DRAWING, kind + "，" + device] = [
                enlarged, limit("大視窗送出至繪圖指令完成（200 鍵，99%）", 16),
                limit("大視窗送出至繪圖指令完成最長時間", 50), limit("大視窗打字期間單一訊息最長停頓", 50),
                limit("大視窗捲動最長停頓", 50), limit("大視窗打字畫面時間（200 鍵，99%）", 16),
                limit("大視窗打字最長停頓", 50), limit("大視窗工作集", 150, "MiB"), "量測期間繪圖方式沒有改變"]
    return groups


def check_targets(lines):
    groups = catalog()
    missing = {(title, mode, item) for (title, mode), items in groups.items() for item in items}
    if len(missing) != TARGETS:
        raise ValueError("incomplete target catalog")
    title = mode = ""
    parked = reloaded = 0
    for line in lines:
        if line.startswith("== ") and line.endswith(" =="):
            title, mode = line[3:-3], ""
        elif title == DRAWING and line.endswith("："):
            mode = line[:-1]
        if not line.startswith("達標  "):
            continue
        item = line[4:].strip()
        if "{" in item or "}" in item:
            raise ValueError("missing measurement value")
        value = re.fullmatch(r"(.+)：([0-9]+(?:\.[0-9]+)?) (\S+)（目標 ([0-9]+) 以內）", item)
        if value:
            if Decimal(value[2]) > Decimal(value[4]):
                raise ValueError("reported value exceeds the limit")
            item = item[:value.start(2)] + "{value}" + item[value.end(2):]
        item = re.sub(r"（(?:[1-9][0-9]{2}|1000) 個畫面）", "（{frames} 個畫面）", item)
        released = re.fullmatch(r"背景頁籤已釋放 ([0-9]{1,3}) 份內容，與暫放的 \1 份相符", item)
        if released:
            parked = int(released[1])
            item = item.replace(released[1], "{parked}")
        reread = re.fullmatch(r"逐位元組核對 100 份內容，切回時自動重讀 ([0-9]{1,3}) 份", item)
        if reread:
            reloaded = int(reread[1])
            item = item[:reread.start(1)] + "{reloaded} 份"
        key = title, mode, item
        if key not in missing:
            raise ValueError(f"unexpected or repeated measurement in {title} {mode}: {item}")
        missing.remove(key)
    if missing or not 0 < parked <= reloaded <= 100:
        raise ValueError("missing target or inconsistent tab counts")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity():
    env = os.environ
    values = dict(commit=env["GITHUB_SHA"], build=env["PACKAGE_RUN"],
                  editor=env["EDIT_SHA256"], bench=env["BENCH_SHA256"])
    if (values["build"] != f'{env["GITHUB_RUN_ID"]}-{env["GITHUB_RUN_ATTEMPT"]}'
            or not re.fullmatch(r"[0-9a-f]{40}", values["commit"])
            or not all(re.fullmatch(r"[0-9a-f]{64}", values[k]) for k in ("editor", "bench"))):
        raise ValueError("missing or stale package identity")
    return values


def executables(folder, expected):
    for name, key in (("fastedit.exe", "editor"), ("fastedit-bench.exe", "bench")):
        if digest(folder / name) != expected[key]:
            raise ValueError(f"{name} did not match the package")


def evidence(folder):
    report, = folder.glob("FastEdit-量測結果-*.txt")
    text = report.read_bytes().decode("utf-8-sig")
    lines = text.splitlines()
    if (not re.fullmatch(r"FastEdit \S+ 量測結果", lines[0] if lines else "")
            or lines.count("測試位置：本機磁碟，檔案大小比例 1") != 1
            or not text.endswith("\r\n未量測：0 項\r\n未達標或未完成的項目：0\r\n")
            or sum(s.startswith(("未量測：", "未達標或未完成的項目：")) for s in lines) != 2
            or any(s.startswith("未達  ") for s in lines)):
        raise ValueError("missing, incomplete or unsuccessful measurement")
    check_targets(lines)
    files = {report.name: digest(report)}
    for name in SHOTS:
        path = folder / f"{name}.png"
        if not path.is_file():
            raise ValueError(f"missing {name} picture")
        with path.open("rb") as image:
            if image.read(8) != b"\x89PNG\r\n\x1a\n":
                raise ValueError(f"invalid {name} picture")
        files[path.name] = digest(path)
    if {p.name for p in folder.iterdir()} - files.keys() - {"verified.json"}:
        raise ValueError("unexpected measurement output")
    return files


def record(folder, expected, run):
    if run not in RUNS:
        raise ValueError("unknown measurement run")
    return {**expected, "run": run, "files": evidence(folder)}


def seal(folder, programs, expected, run):
    executables(programs, expected)
    result = record(folder, expected, run)
    with (folder / "verified.json").open("x", encoding="utf-8") as f:
        json.dump(result, f, sort_keys=True)


def aggregate(root, expected):
    if set(root.iterdir()) != {root / f"measurements-{run}" for run in RUNS}:
        raise ValueError("expected exactly three measurement artifacts")
    for run in RUNS:
        folder = root / f"measurements-{run}"
        result = json.loads((folder / "verified.json").read_text(encoding="utf-8"))
        if result != record(folder, expected, run):
            raise ValueError(f"measurement {run} does not match this run")


if __name__ == "__main__":
    source = identity()
    if sys.argv[1:] == ["check"]:
        executables(Path("exe"), source)
    elif sys.argv[1:] == ["seal"]:
        seal(Path("out"), Path("exe"), source, int(os.environ["MACHINE"]))
    elif sys.argv[1:] == ["aggregate"]:
        aggregate(Path("runs"), source)
        print(f"{len(RUNS)} runs passed {TARGETS} targets each", source)
    else:
        sys.exit("usage: measurements.py check|seal|aggregate")
