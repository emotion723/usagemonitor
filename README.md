# Usage Monitor Lite

在 Windows 10/11 工作列即時顯示 **Claude Code**、**Codex** 與 **Antigravity**（Gemini + Claude/GPT 雙池）的用量與重置倒數，無須切換視窗查詢。

## 解決的問題

原專案 [CodeZeno/Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor) 採用 `egui` 與 DirectX 11 / DirectComposition 以支援主題編輯器與桌布元件，但僅作工作列監控時，執行檔與常駐記憶體占用較高。
本專案保留原本的多服務輪詢與憑證處理邏輯，改以 **Rust + 純 Win32 GDI** 重寫介面，移除 GPU 與 GUI 框架依賴：

| 同機實測（Windows 11，三家同時輪詢） | 原版 v2.27.0 | Lite | 差異 |
| :--- | ---: | ---: | ---: |
| 執行檔大小 | 7.61 MB | **1.12 MB** | -85.3% |
| Private Bytes | 18.70 MB | **5.15 MB** | -72.5% |
| Working Set | 110.90 MB | **22.43 MB** | -79.8% |
| 載入 GPU DLL（`d3d11` / `dxgi` / `dcomp`） | 有 | **無** | — |

> 以上為同台 Windows 11 本機實測結果，實際記憶體占用會依系統環境略有差異；Lite 於輪詢完成後主動精簡工作集，閒置時 Working Set 可再降至 4 MB 以下。

## 特色

- **無須額外登入、重隱私**：沿用本機各官方工具既有登入狀態、只連官方端點，無遙測（憑證續期或 Claude 備援查詢時可能發送極短請求）。
- **原生工作列整合**：支援工作列嵌入、拖出成置頂懸浮卡與拖回吸附；Explorer 重啟後自動復原。
- **3 種外觀與深淺色**：右鍵即時切換 Classic v1 / Fluent Quad / Classic Vertical，自動跟隨系統主題。
- **單檔免安裝**：繁體中文右鍵選單與開機啟動開關，單一 `.exe` 複製即可執行。

## 編譯

需要 Windows 10/11 與 Rust MSVC 工具鏈：

```powershell
cargo build --release   # 產出 target\release\usage-monitor-lite.exe
```

## 授權與致謝

本專案為個人非官方輕量改編版，依 [MIT License](LICENSE) 釋出；輪詢與憑證引擎改編自 [CodeZeno/Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor)。
