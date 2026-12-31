import AppKit
import Foundation
import WebKit

final class AppDelegate: NSObject, NSApplicationDelegate, WKNavigationDelegate, WKUIDelegate, WKDownloadDelegate {
    private var window: NSWindow!
    private var webView: WKWebView!
    private var serverProcess: Process?
    private var port: UInt16 = 8765
    private var workspaceURL: URL!
    private var runtimeFileURL: URL!
    private var pendingDownloadDestinations: [ObjectIdentifier: URL] = [:]

    private var serverURL: URL {
        URL(string: "http://127.0.0.1:\(port)")!
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let appSupport = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("CzzEdit", isDirectory: true)
        runtimeFileURL = appSupport.appendingPathComponent("runtime.json")

        if let customWs = ProcessInfo.processInfo.environment["CZZEDIT_WORKSPACE"], !customWs.isEmpty {
            workspaceURL = URL(fileURLWithPath: customWs, isDirectory: true)
        } else {
            workspaceURL = appSupport.appendingPathComponent("workspace", isDirectory: true)
        }

        try? FileManager.default.createDirectory(at: appSupport, withIntermediateDirectories: true)
        try? FileManager.default.createDirectory(at: workspaceURL, withIntermediateDirectories: true)

        buildMainMenu()
        buildMainWindow()

        if let existingPort = readHealthyExistingPort() {
            port = existingPort
            loadServerUI()
            return
        }

        port = findFreePort(startingAt: 8765, count: 31)
        startBundledServer()
    }

    private func buildMainMenu() {
        let mainMenu = NSMenu()

        // App Menu
        let appItem = NSMenuItem()
        mainMenu.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "CzzEdit 정보", action: #selector(showAbout), keyEquivalent: "")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "저장 폴더 열기 (Finder)", action: #selector(openWorkspaceFolder), keyEquivalent: "f")
        appMenu.addItem(withTitle: "외부 브라우저에서 열기", action: #selector(openExternalBrowser), keyEquivalent: "o")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "CzzEdit 종료", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        // Edit Menu (enables Cmd+C/V/X/A/Z in WKWebView inputs)
        let editItem = NSMenuItem()
        mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "편집")
        editMenu.addItem(withTitle: "실행 취소", action: Selector(("undo:")), keyEquivalent: "z")
        let redoItem = editMenu.addItem(withTitle: "다시 실행", action: Selector(("redo:")), keyEquivalent: "z")
        redoItem.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(NSMenuItem.separator())
        editMenu.addItem(withTitle: "오려두기", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "복사", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "붙여넣기", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "전체 선택", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu

        // View Menu
        let viewItem = NSMenuItem()
        mainMenu.addItem(viewItem)
        let viewMenu = NSMenu(title: "보기")
        viewMenu.addItem(withTitle: "새로고침", action: #selector(reloadWebView), keyEquivalent: "r")
        viewItem.submenu = viewMenu

        // Window Menu
        let winItem = NSMenuItem()
        mainMenu.addItem(winItem)
        let winMenu = NSMenu(title: "윈도우")
        winMenu.addItem(withTitle: "최소화", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        winMenu.addItem(withTitle: "닫기", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        winItem.submenu = winMenu

        NSApp.mainMenu = mainMenu
    }

    private func buildMainWindow() {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.mediaTypesRequiringUserActionForPlayback = []
        if ProcessInfo.processInfo.environment["CZZEDIT_DEVTOOLS"] == "1" {
            config.preferences.setValue(true, forKey: "developerExtrasEnabled")
        }

        webView = WKWebView(frame: .zero, configuration: config)
        webView.navigationDelegate = self
        webView.uiDelegate = self
        webView.setValue(false, forKey: "drawsBackground")

        let rect = NSRect(x: 0, y: 0, width: 1360, height: 880)
        window = NSWindow(
            contentRect: rect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "CzzEdit · v0.5.2-alpha (Rust)"
        window.minSize = NSSize(width: 900, height: 640)
        window.backgroundColor = NSColor(calibratedRed: 0.059, green: 0.082, blue: 0.071, alpha: 1.0)
        window.titlebarAppearsTransparent = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = webView
        window.center()
        window.setFrameAutosaveName("CzzEditMainWindow")
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        let splash = """
        <!doctype html><html lang="ko"><head><meta charset="utf-8">
        <style>
        html,body{margin:0;height:100%;background:#0f1512;color:#e6f0eb;font-family:-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;flex-direction:column;gap:12px}
        .badge{background:#1c4d3a;color:#95e6af;padding:6px 14px;border-radius:999px;font-size:13px;font-weight:600}
        p{color:#9ab0a5;font-size:14px;margin:0}
        </style></head><body>
        <div class="badge">CzzEdit v0.5.2-alpha · Rust</div>
        <p>로컬 엔진을 시작하고 있습니다…</p>
        </body></html>
        """
        webView.loadHTMLString(splash, baseURL: nil)
    }

    private func startBundledServer() {
        guard let resURL = Bundle.main.resourceURL else {
            showError("앱 리소스 경로를 찾을 수 없습니다.")
            NSApp.terminate(nil)
            return
        }
        let binURL = resURL.appendingPathComponent("bin/czzedit-server")
        let webURL = resURL.appendingPathComponent("web")

        let process = Process()
        process.executableURL = binURL
        process.arguments = [
            "--workspace", workspaceURL.path,
            "--port", String(port),
            "--web-dir", webURL.path,
        ]
        let logURL = workspaceURL.appendingPathComponent("server.log")
        FileManager.default.createFile(atPath: logURL.path, contents: nil)
        if let logHandle = try? FileHandle(forWritingTo: logURL) {
            process.standardOutput = logHandle
            process.standardError = logHandle
        }

        do {
            try process.run()
            serverProcess = process
            writeRuntimeInfo(pid: process.processIdentifier, port: port)
        } catch {
            showError("서버 실행 실패: \(error.localizedDescription)")
            NSApp.terminate(nil)
            return
        }

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self = self else { return }
            var ready = false
            for _ in 0..<50 {
                if self.checkHealth(port: self.port) {
                    ready = true
                    break
                }
                Thread.sleep(forTimeInterval: 0.1)
            }
            DispatchQueue.main.async {
                if ready {
                    self.loadServerUI()
                } else {
                    self.showError("로컬 서버 응답이 지연되고 있습니다. 로그: \(logURL.path)")
                }
            }
        }
    }

    private func loadServerUI() {
        webView.load(URLRequest(url: serverURL))
    }

    // MARK: - Actions
    @objc private func reloadWebView() {
        webView.reload()
    }

    @objc private func openExternalBrowser() {
        NSWorkspace.shared.open(serverURL)
    }

    @objc private func openWorkspaceFolder() {
        NSWorkspace.shared.open(workspaceURL)
    }

    @objc private func showAbout() {
        let alert = NSAlert()
        alert.messageText = "CzzEdit v0.5.2-alpha"
        alert.informativeText = "엔진: Rust (arm64 native)\n창: macOS WKWebView\n저장 폴더: \(workspaceURL.path)"
        alert.runModal()
    }

    // MARK: - WKNavigationDelegate
    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.allow)
            return
        }
        if url.scheme == "blob" && navigationAction.shouldPerformDownload {
            decisionHandler(.download)
            return
        }
        if url.scheme == "about" || url.scheme == "data" || url.scheme == "blob" {
            decisionHandler(.allow)
            return
        }
        let isLocal = (url.host == "127.0.0.1" || url.host == "localhost") && url.port == Int(port)
        if isLocal && url.path.hasPrefix("/files/") {
            decisionHandler(.download)
            return
        }
        if isLocal {
            decisionHandler(.allow)
        } else if url.scheme == "http" || url.scheme == "https" {
            NSWorkspace.shared.open(url)
            decisionHandler(.cancel)
        } else {
            decisionHandler(.cancel)
        }
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        if let http = navigationResponse.response as? HTTPURLResponse {
            let disp = http.value(forHTTPHeaderField: "Content-Disposition")?.lowercased() ?? ""
            if disp.contains("attachment") {
                decisionHandler(.download)
                return
            }
        }
        if !navigationResponse.canShowMIMEType {
            decisionHandler(.download)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = self
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = self
    }

    // MARK: - WKDownloadDelegate
    func download(
        _ download: WKDownload,
        decideDestinationUsing response: URLResponse,
        suggestedFilename: String,
        completionHandler: @escaping (URL?) -> Void
    ) {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = suggestedFilename
        panel.directoryURL = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
        panel.beginSheetModal(for: window) { [weak self] res in
            if res == .OK, let dest = panel.url {
                try? FileManager.default.removeItem(at: dest)
                self?.pendingDownloadDestinations[ObjectIdentifier(download)] = dest
                completionHandler(dest)
            } else {
                completionHandler(nil)
            }
        }
    }

    func downloadDidFinish(_ download: WKDownload) {
        let key = ObjectIdentifier(download)
        if let dest = pendingDownloadDestinations.removeValue(forKey: key) {
            NSWorkspace.shared.activateFileViewerSelecting([dest])
        }
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        pendingDownloadDestinations.removeValue(forKey: ObjectIdentifier(download))
        showError("파일 다운로드 실패: \(error.localizedDescription)")
    }

    // MARK: - WKUIDelegate
    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url {
            let isLocal = (url.host == "127.0.0.1" || url.host == "localhost") && url.port == Int(port)
            if isLocal && url.path.hasPrefix("/files/") {
                webView.load(URLRequest(url: url))
            } else if url.scheme == "http" || url.scheme == "https" {
                NSWorkspace.shared.open(url)
            }
        }
        return nil
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptAlertPanelWithMessage message: String,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping () -> Void
    ) {
        let alert = NSAlert()
        alert.messageText = "CzzEdit"
        alert.informativeText = message
        alert.beginSheetModal(for: window) { _ in completionHandler() }
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptConfirmPanelWithMessage message: String,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping (Bool) -> Void
    ) {
        let alert = NSAlert()
        alert.messageText = "CzzEdit"
        alert.informativeText = message
        alert.addButton(withTitle: "확인")
        alert.addButton(withTitle: "취소")
        alert.beginSheetModal(for: window) { res in completionHandler(res == .alertFirstButtonReturn) }
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptTextInputPanelWithPrompt prompt: String,
        defaultText: String?,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping (String?) -> Void
    ) {
        let alert = NSAlert()
        alert.messageText = "CzzEdit"
        alert.informativeText = prompt
        alert.addButton(withTitle: "확인")
        alert.addButton(withTitle: "취소")
        let tf = NSTextField(frame: NSRect(x: 0, y: 0, width: 280, height: 24))
        tf.stringValue = defaultText ?? ""
        alert.accessoryView = tf
        alert.beginSheetModal(for: window) { res in
            completionHandler(res == .alertFirstButtonReturn ? tf.stringValue : nil)
        }
    }

    // MARK: - Lifecycle
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        stopServer()
    }

    private func stopServer() {
        if let proc = serverProcess, proc.isRunning {
            proc.terminate()
            let deadline = Date().addingTimeInterval(2.0)
            while proc.isRunning && Date() < deadline {
                Thread.sleep(forTimeInterval: 0.05)
            }
            if proc.isRunning {
                kill(proc.processIdentifier, SIGKILL)
            }
        }
        serverProcess = nil
        try? FileManager.default.removeItem(at: runtimeFileURL)
    }

    private func readHealthyExistingPort() -> UInt16? {
        guard let data = try? Data(contentsOf: runtimeFileURL),
              let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let p = json["port"] as? Int, p > 0 && p < 65536 else {
            return nil
        }
        let existingPort = UInt16(p)
        if checkHealth(port: existingPort) {
            return existingPort
        }
        try? FileManager.default.removeItem(at: runtimeFileURL)
        return nil
    }

    private func writeRuntimeInfo(pid: Int32, port: UInt16) {
        let info: [String: Any] = ["pid": pid, "port": Int(port)]
        if let data = try? JSONSerialization.data(withJSONObject: info) {
            try? data.write(to: runtimeFileURL)
        }
    }

    private func checkHealth(port: UInt16) -> Bool {
        guard let url = URL(string: "http://127.0.0.1:\(port)/api/health") else { return false }
        var req = URLRequest(url: url, timeoutInterval: 0.4)
        req.httpMethod = "GET"
        let sem = DispatchSemaphore(value: 0)
        var ok = false
        URLSession.shared.dataTask(with: req) { data, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200,
               let data = data,
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               obj["ok"] as? Bool == true {
                ok = true
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 0.5)
        return ok
    }

    private func findFreePort(startingAt start: UInt16, count: UInt16) -> UInt16 {
        for offset in 0..<count {
            let candidate = start + offset
            let fd = socket(AF_INET, SOCK_STREAM, 0)
            if fd < 0 { continue }
            defer { close(fd) }
            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_port = candidate.bigEndian
            addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
            let result = withUnsafePointer(to: &addr) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
            if result == 0 {
                return candidate
            }
        }
        return start
    }

    private func showError(_ message: String) {
        let alert = NSAlert()
        alert.alertStyle = .critical
        alert.messageText = "CzzEdit 실행 오류"
        alert.informativeText = message
        alert.runModal()
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
