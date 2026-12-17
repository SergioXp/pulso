import Cocoa
import WebKit

private let defaultDashboardURL = URL(string: "http://127.0.0.1:8787/")!
private let discoveryRelativePath = "state/dashboard.json"
private let botBinaryRelativePath = "target/release/trading-crypto-bot"
private let backgroundColor = NSColor(calibratedRed: 0.05, green: 0.07, blue: 0.12, alpha: 1)

private struct DashboardDiscovery: Decodable {
    let app: String?
    let url: String
}

final class AppDelegate: NSObject, NSApplicationDelegate, WKNavigationDelegate, WKDownloadDelegate, WKScriptMessageHandler {
    private var window: NSWindow!
    private var webView: WKWebView!
    private var dashboardURL = defaultDashboardURL
    private var lastBotLaunchAttempt = Date.distantPast
    private var healthWaitGeneration = 0
    private var offlineShown = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        buildMenu()

        let configuration = WKWebViewConfiguration()
        configuration.userContentController.add(self, name: "pulsoRetry")
        let web = WKWebView(frame: .zero, configuration: configuration)
        web.navigationDelegate = self
        web.underPageBackgroundColor = backgroundColor
        webView = web

        let frame = NSRect(x: 0, y: 0, width: 1320, height: 880)
        web.frame = frame
        web.autoresizingMask = [.width, .height]

        let win = NSWindow(
            contentRect: frame,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "Pulso"
        win.minSize = NSSize(width: 980, height: 640)
        win.tabbingMode = .disallowed
        win.isReleasedWhenClosed = false
        win.backgroundColor = backgroundColor
        win.contentView = web
        if !win.setFrameUsingName("PulsoMainWindow") {
            win.center()
        }
        win.setFrameAutosaveName("PulsoMainWindow")
        window = win
        win.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        ensureBotAndLoad()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool {
        true
    }

    // MARK: - Arranque del bot

    private func ensureBotAndLoad(showConnecting: Bool = true) {
        updateDashboardURLFromDiscovery()
        checkHealth { [weak self] healthy in
            guard let self else { return }
            if healthy {
                self.loadDashboard()
                return
            }
            if self.isBotRunning() {
                if showConnecting {
                    self.showStatusPage(
                        title: "Conectando con el bot…",
                        message: "El proceso está en marcha. Pulso está buscando el panel local en <code>\(self.dashboardDisplayAddress)</code>."
                    )
                }
                self.waitForDashboard(attemptsLeft: 20)
                return
            }
            let now = Date()
            if now.timeIntervalSince(self.lastBotLaunchAttempt) < 10 {
                self.waitForDashboard(attemptsLeft: 20)
                return
            }
            self.lastBotLaunchAttempt = now
            if self.startBot() {
                self.showStatusPage(
                    title: "Iniciando el bot…",
                    message: "Pulso está arrancando el bot. El panel se abrirá automáticamente cuando esté listo."
                )
                self.waitForDashboard(attemptsLeft: 40)
            } else {
                self.showStatusPage(
                    title: "No se pudo iniciar el bot",
                    message: "No se encontró el ejecutable <code>\(botBinaryRelativePath)</code> o falló al arrancar. Comprueba que el proyecto siga en su carpeta o inicia el bot a mano."
                )
            }
        }
    }

    private var dashboardDisplayAddress: String {
        let host = dashboardURL.host ?? "127.0.0.1"
        let displayHost = host.contains(":") ? "[\(host)]" : host
        if let port = dashboardURL.port {
            return "\(displayHost):\(port)"
        }
        return displayHost
    }

    private func updateDashboardURLFromDiscovery() {
        guard let root = projectRoot() else { return }
        let file = root.appendingPathComponent(discoveryRelativePath)
        guard let data = try? Data(contentsOf: file),
              let discovery = try? JSONDecoder().decode(DashboardDiscovery.self, from: data),
              discovery.app == nil || discovery.app == "pulso",
              let url = URL(string: discovery.url),
              let normalized = normalizeDashboardURL(url) else { return }
        dashboardURL = normalized
    }

    private func normalizeDashboardURL(_ url: URL) -> URL? {
        guard url.scheme?.lowercased() == "http", let host = url.host?.lowercased() else { return nil }
        guard host == "127.0.0.1" || host == "localhost" || host == "::1" else { return nil }
        guard let port = url.port, (1...65535).contains(port) else { return nil }
        var components = URLComponents()
        components.scheme = "http"
        components.host = host.contains(":") ? "[\(host)]" : host
        components.port = port
        components.path = "/"
        return components.url
    }

    private func waitForDashboard(attemptsLeft: Int) {
        healthWaitGeneration += 1
        pollDashboard(attemptsLeft: attemptsLeft, generation: healthWaitGeneration)
    }

    private func pollDashboard(attemptsLeft: Int, generation: Int) {
        guard generation == healthWaitGeneration else { return }
        updateDashboardURLFromDiscovery()
        checkHealth { [weak self] healthy in
            guard let self, generation == self.healthWaitGeneration else { return }
            if healthy {
                self.loadDashboard()
                return
            }
            if attemptsLeft > 0 {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                    self?.pollDashboard(attemptsLeft: attemptsLeft - 1, generation: generation)
                }
            } else {
                self.showOfflinePage()
            }
        }
    }

    private func checkHealth(_ completion: @escaping (Bool) -> Void) {
        var request = URLRequest(
            url: dashboardURL.appendingPathComponent("api/health"),
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: 1.2
        )
        request.httpMethod = "GET"
        URLSession.shared.dataTask(with: request) { data, response, _ in
            var healthy = false
            if let http = response as? HTTPURLResponse,
               (200..<300).contains(http.statusCode),
               let data,
               let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               object["status"] as? String == "ok",
               object["app"] == nil || object["app"] as? String == "pulso" {
                healthy = true
            }
            DispatchQueue.main.async { completion(healthy) }
        }.resume()
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "pulsoRetry" else { return }
        ensureBotAndLoad(showConnecting: false)
    }

    private func projectRoot() -> URL? {
        var candidates: [URL] = [Bundle.main.bundleURL.deletingLastPathComponent().deletingLastPathComponent()]
        if let configured = Bundle.main.object(forInfoDictionaryKey: "PulsoProjectRoot") as? String {
            candidates.append(URL(fileURLWithPath: configured, isDirectory: true))
        }
        return candidates.first {
            FileManager.default.isExecutableFile(atPath: $0.appendingPathComponent(botBinaryRelativePath).path)
        }
    }

    private func isBotRunning() -> Bool {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/pgrep")
        process.arguments = ["-x", "trading-crypto-bot"]
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return false
        }
        process.waitUntilExit()
        return process.terminationStatus == 0
    }

    private func startBot() -> Bool {
        guard let root = projectRoot() else { return false }
        let binary = root.appendingPathComponent(botBinaryRelativePath)
        let logsDir = root.appendingPathComponent("logs", isDirectory: true)
        try? FileManager.default.createDirectory(at: logsDir, withIntermediateDirectories: true)

        let formatter = DateFormatter()
        formatter.calendar = Calendar(identifier: .gregorian)
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "yyyy-MM-dd"
        let logURL = logsDir.appendingPathComponent("console-\(formatter.string(from: Date())).log")
        if !FileManager.default.fileExists(atPath: logURL.path) {
            FileManager.default.createFile(atPath: logURL.path, contents: nil)
        }
        let logHandle = try? FileHandle(forWritingTo: logURL)
        logHandle?.seekToEndOfFile()

        let process = Process()
        process.executableURL = binary
        process.currentDirectoryURL = root
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = logHandle ?? FileHandle.nullDevice
        process.standardError = logHandle ?? FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            try? logHandle?.close()
            return false
        }
        try? logHandle?.close()
        return true
    }

    private func loadDashboard() {
        offlineShown = false
        var request = URLRequest(url: dashboardURL, cachePolicy: .useProtocolCachePolicy, timeoutInterval: 5)
        request.setValue("PulsoMacApp/1.0", forHTTPHeaderField: "User-Agent")
        webView.load(request)
    }

    // MARK: - Página de estado / sin conexión

    private func statusPageHTML(title: String, message: String) -> String {
        """
        <!doctype html>
        <html lang="es">
        <head>
        <meta charset="utf-8">
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <title>Pulso · \(title)</title>
        <style>
          :root { color-scheme: dark; }
          body {
            margin: 0; min-height: 100vh; display: grid; place-items: center;
            background: #0d1220; color: #e8ecf7;
            font: 15px/1.5 -apple-system, BlinkMacSystemFont, sans-serif;
          }
          main { max-width: 440px; padding: 32px; text-align: center; }
          h1 { margin: 0 0 10px; font-size: 20px; }
          p { margin: 0 0 8px; color: #a9b4cd; }
          .hint { font-size: 13px; color: #7f8aa5; }
          code { color: #c8c0ff; }
          button {
            margin-top: 14px; padding: 9px 18px; border: 0; border-radius: 9px;
            cursor: pointer; background: #8b7cff; color: #0b1020;
            font: inherit; font-weight: 600;
          }
          button:hover { background: #a195ff; }
        </style>
        </head>
        <body>
        <main>
          <h1>\(title)</h1>
          <p>\(message)</p>
          <button type="button" id="retry">Reintentar ahora</button>
          <p class="hint">Se reintentará automáticamente cada 3 segundos.</p>
        </main>
        <script>
          function retry() {
            if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.pulsoRetry) {
              window.webkit.messageHandlers.pulsoRetry.postMessage("retry");
            }
          }
          document.getElementById("retry").addEventListener("click", retry);
          setInterval(retry, 3000);
        </script>
        </body>
        </html>
        """
    }

    private func showStatusPage(title: String, message: String) {
        offlineShown = false
        webView.loadHTMLString(statusPageHTML(title: title, message: message), baseURL: dashboardURL)
    }

    private func showOfflinePage() {
        if offlineShown { return }
        showStatusPage(
            title: "No se puede conectar con el bot",
            message: "El panel local de Pulso no responde en <code>\(dashboardDisplayAddress)</code>. Comprueba que el proceso <code>trading-crypto-bot</code> esté en marcha."
        )
        offlineShown = true
    }

    // MARK: - Navegación

    private func isInternalURL(_ url: URL) -> Bool {
        guard let scheme = url.scheme?.lowercased() else { return false }
        if scheme == "about" || scheme == "data" || scheme == "blob" {
            return true
        }
        guard let baseHost = dashboardURL.host?.lowercased(), let basePort = dashboardURL.port else { return false }
        return scheme == "http" && url.host?.lowercased() == baseHost && url.port == basePort
    }

    private func openExternal(_ url: URL) {
        guard let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https" || scheme == "mailto" else {
            return
        }
        NSWorkspace.shared.open(url)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.allow)
            return
        }
        if navigationAction.shouldPerformDownload {
            decisionHandler(.download)
            return
        }
        if isInternalURL(url) {
            decisionHandler(.allow)
            return
        }
        if navigationAction.navigationType == .linkActivated || navigationAction.targetFrame == nil {
            openExternal(url)
        }
        decisionHandler(.cancel)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        decisionHandler(navigationResponse.canShowMIMEType ? .allow : .download)
    }

    private func handleFailure(_ error: Error) {
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled {
            return
        }
        showOfflinePage()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        handleFailure(error)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        handleFailure(error)
    }

    // MARK: - Descargas (exportar CSV/JSON)

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        download.delegate = self
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        download.delegate = self
    }

    func download(
        _ download: WKDownload,
        decideDestinationUsing response: URLResponse,
        suggestedFilename: String,
        completionHandler: @escaping (URL?) -> Void
    ) {
        let directory = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Downloads")
        let rawName = URL(fileURLWithPath: suggestedFilename).lastPathComponent
        let name = rawName.isEmpty || rawName == "." || rawName == ".." ? "pulso.csv" : rawName
        let ext = (name as NSString).pathExtension
        let base = ext.isEmpty ? name : (name as NSString).deletingPathExtension
        var target = directory.appendingPathComponent(name)
        var suffix = 2
        while FileManager.default.fileExists(atPath: target.path) {
            let candidate = ext.isEmpty ? "\(base)-\(suffix)" : "\(base)-\(suffix).\(ext)"
            target = directory.appendingPathComponent(candidate)
            suffix += 1
        }
        completionHandler(target)
    }

    // MARK: - Menú

    @objc private func reloadPage(_ sender: Any?) {
        ensureBotAndLoad()
    }

    private func menuItem(_ title: String, _ action: Selector, _ key: String = "", target: AnyObject? = nil) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.target = target
        return item
    }

    private func buildMenu() {
        let mainMenu = NSMenu()

        let appItem = NSMenuItem()
        mainMenu.addItem(appItem)
        let appMenu = NSMenu()
        appItem.submenu = appMenu
        appMenu.addItem(menuItem("Acerca de Pulso", #selector(NSApplication.orderFrontStandardAboutPanel(_:))))
        appMenu.addItem(.separator())
        appMenu.addItem(menuItem("Ocultar Pulso", #selector(NSApplication.hide(_:)), "h"))
        appMenu.addItem(menuItem("Salir de Pulso", #selector(NSApplication.terminate(_:)), "q"))

        let editItem = NSMenuItem()
        mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "Edición")
        editItem.submenu = editMenu
        editMenu.addItem(menuItem("Deshacer", Selector(("undo:")), "z"))
        let redo = menuItem("Rehacer", Selector(("redo:")), "z")
        redo.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(redo)
        editMenu.addItem(.separator())
        editMenu.addItem(menuItem("Cortar", #selector(NSText.cut(_:)), "x"))
        editMenu.addItem(menuItem("Copiar", #selector(NSText.copy(_:)), "c"))
        editMenu.addItem(menuItem("Pegar", #selector(NSText.paste(_:)), "v"))
        editMenu.addItem(menuItem("Seleccionar todo", #selector(NSText.selectAll(_:)), "a"))

        let viewItem = NSMenuItem()
        mainMenu.addItem(viewItem)
        let viewMenu = NSMenu(title: "Ver")
        viewItem.submenu = viewMenu
        viewMenu.addItem(menuItem("Recargar", #selector(reloadPage(_:)), "r", target: self))

        let windowItem = NSMenuItem()
        mainMenu.addItem(windowItem)
        let windowMenu = NSMenu(title: "Ventana")
        windowItem.submenu = windowMenu
        windowMenu.addItem(menuItem("Minimizar", #selector(NSWindow.performMiniaturize(_:)), "m"))
        windowMenu.addItem(menuItem("Zoom", #selector(NSWindow.performZoom(_:))))
        NSApp.windowsMenu = windowMenu

        NSApp.mainMenu = mainMenu
    }
}

let application = NSApplication.shared
let delegate = AppDelegate()
application.delegate = delegate
application.setActivationPolicy(.regular)
application.run()
