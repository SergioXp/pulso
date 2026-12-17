(() => {
  "use strict";

  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));
  const API_TIMEOUT_MS = 12000;
  async function apiFetch(input, init = {}) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), API_TIMEOUT_MS);
    try {
      return await globalThis.fetch(input, { ...init, signal: controller.signal });
    } catch (error) {
      if (error && error.name === "AbortError") throw new Error("Tiempo de espera agotado");
      throw error;
    } finally {
      clearTimeout(timer);
    }
  }

  const VIEW_META = {
    overview: ["Panel general", "Resumen"],
    positions: ["Cartera simulada", "Posiciones"],
    market: ["Oportunidades", "Mercado"],
    trades: ["Historial", "Operaciones"],
    learning: ["Evolución automática", "Aprendizaje"],
    api: ["Infraestructura", "Latencia API"],
    events: ["Trazabilidad", "Registro"],
    config: ["Ajustes", "Configuración"],
    help: ["Guía integrada", "Ayuda"],
  };

  const AGENT_LABELS = {
    system: "Sistema",
    scanner: "Scanner",
    analyzer: "Analizador",
    filter: "Filtro",
    buyer: "Comprador",
    sell_monitor: "Ventas",
    reconcile: "Reconciliación",
    logger: "Logger",
  };

  const ICONS = {
    wallet: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7a2 2 0 0 1 2-2h11v4"/><rect x="4" y="7" width="16" height="12" rx="2"/><path d="M16 13h.01"/></svg>',
    trendUp: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m3 17 6-6 4 4 8-8"/><path d="M15 7h6v6"/></svg>',
    target: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="8"/><circle cx="12" cy="12" r="4"/><circle cx="12" cy="12" r="1" fill="currentColor"/></svg>',
    receipt: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3h12v18l-3-2-3 2-3-2-3 2V3Z"/><path d="M9 8h6M9 12h6M9 16h3"/></svg>',
    activity: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h4l2.5-7 5 14 2.5-7h4"/></svg>',
    shield: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 4 6v6c0 4.5 3.4 8.2 8 9 4.6-.8 8-4.5 8-9V6l-8-3Z"/><path d="m9 12 2 2 4-4"/></svg>',
    inbox: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 5h16v14H4z"/><path d="M4 13h5l1.5 2h3L15 13h5"/></svg>',
    server: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="7" rx="2"/><rect x="3" y="13" width="18" height="7" rx="2"/><path d="M7 7.5h.01M7 16.5h.01M11 7.5h4M11 16.5h4"/></svg>',
  };

  const state = {
    data: null,
    view: "overview",
    chartRange: "all",
    eventsLevel: "all",
    eventsAgent: "all",
    eventsRange: "all",
    eventsSearch: "",
    expandedMarkets: new Set(),
    expandedTrades: new Set(),
    expandedEvents: new Set(),
    lastFetch: null,
    isFetching: false,
    offline: false,
    chartCacheKey: "",
    eventsCacheKey: "",
    apiCacheKey: "",
    configDraft: null,
    configDirty: false,
    configSaving: false,
    configError: "",
    liveDirty: false,
    liveSaving: false,
    liveError: "",
    pauseBusy: false,
    closingPositions: new Set(),
    positionHistory: new Map(),
    positionHistoryLoading: new Set(),
    activeQuote: "USDC",
    markets: null,
    marketsError: "",
    marketsSaving: false,
    marketsDirty: false,
    marketsFetching: false,
    learning: null,
    learningError: "",
    learningFetching: false,
    learningLastFetch: 0,
    learningRunId: null,
    expandedLearning: new Set(),
    expandedLearningGens: new Set(),
    learningAdvancedOpen: false,
    learningDeleting: false,
    learningForm: {
      hours: "8",
      generation_hours: "2",
      instances: "4",
      quote: "USDC",
      min_trades: "10",
      target_trades: "10",
      validation_hours: "1",
      base_port: "8790",
      min_rate_limit: "20",
      cache_ttl: "5",
    },
    learningLaunching: false,
    learningStopping: false,
    learningActionError: "",
    configTab: "strategy",
    paper: null,
    paperError: "",
    paperBusy: false,
    paperFetching: false,
    paperLastFetch: 0,
    exchanges: null,
    exchangesError: "",
    exchangesSaving: false,
    exchangesFetching: false,
    exchangesLastFetch: 0,
  };

  // ---------- Formato ----------
  const nfCache = new Map();
  function nf(min, max) {
    const key = `${min}:${max}`;
    if (!nfCache.has(key)) {
      nfCache.set(key, new Intl.NumberFormat("es-ES", { minimumFractionDigits: min, maximumFractionDigits: max }));
    }
    return nfCache.get(key);
  }
  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  function fmtNum(v, min = 2, max = 2) {
    if (!isNum(v)) return "—";
    return nf(min, max).format(v);
  }
  function quoteAsset() {
    return state.activeQuote || "USDC";
  }
  function fmtMoney(v, digits = 2) {
    if (!isNum(v)) return "—";
    return `${nf(digits, digits).format(v)} ${quoteAsset()}`;
  }
  function fmtPct(v, digits = 2, signed = false) {
    if (!isNum(v)) return "—";
    const sign = v > 0 ? (signed ? "+" : "") : v < 0 ? "−" : "";
    return `${sign}${nf(digits, digits).format(Math.abs(v))} %`;
  }
  function fmtPrice(v) {
    if (!isNum(v)) return "—";
    const a = Math.abs(v);
    const decimals = a >= 1000 ? 2 : a >= 1 ? 4 : a >= 0.01 ? 6 : 10;
    return nf(Math.min(2, decimals), decimals).format(v);
  }
  function fmtQty(v) {
    if (!isNum(v)) return "—";
    const a = Math.abs(v);
    const max = a >= 1000 ? 4 : 8;
    return nf(0, max).format(v);
  }
  function fmtCompact(v, withUnit = true) {
    if (!isNum(v)) return "—";
    const a = Math.abs(v);
    let out;
    if (a >= 1e9) out = `${nf(2, 2).format(v / 1e9)} mil M`;
    else if (a >= 1e6) out = `${nf(2, 2).format(v / 1e6)} M`;
    else if (a >= 1e3) out = `${nf(2, 2).format(v / 1e3)} K`;
    else out = nf(0, 2).format(v);
    return withUnit ? `${out} ${quoteAsset()}` : out;
  }
  function fmtBytes(v) {
    if (!isNum(v)) return "—";
    if (v >= 1e6) return `${nf(2, 2).format(v / 1e6)} MB`;
    if (v >= 1e3) return `${nf(1, 1).format(v / 1e3)} KB`;
    return `${nf(0, 0).format(v)} B`;
  }
  function fmtMs(v) {
    if (!isNum(v)) return "—";
    return `${nf(2, 2).format(v)} ms`;
  }
  function toDate(value) {
    if (!value) return null;
    const d = new Date(value);
    return Number.isNaN(d.getTime()) ? null : d;
  }
  function fmtTime(value) {
    const d = toDate(value);
    if (!d) return "—";
    return new Intl.DateTimeFormat("es-ES", { hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(d);
  }
  function fmtDateTime(value) {
    const d = toDate(value);
    if (!d) return "—";
    return new Intl.DateTimeFormat("es-ES", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(d);
  }
  function fmtShortDate(value, withTime = true) {
    const d = toDate(value);
    if (!d) return "—";
    const opts = withTime
      ? { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" }
      : { day: "2-digit", month: "short" };
    return new Intl.DateTimeFormat("es-ES", opts).format(d);
  }
  function fmtDuration(secs) {
    if (!isNum(secs) || secs < 0) return "—";
    const s = Math.floor(secs);
    if (s < 60) return `${s} s`;
    const m = Math.floor(s / 60);
    if (m < 60) return `${m} min ${String(s % 60).padStart(2, "0")} s`;
    const h = Math.floor(m / 60);
    if (h < 24) return `${h} h ${String(m % 60).padStart(2, "0")} min`;
    const d = Math.floor(h / 24);
    return `${d} d ${String(h % 24).padStart(2, "0")} h`;
  }
  function relativeTime(value) {
    const d = toDate(value);
    if (!d) return "—";
    const diff = Math.max(0, Math.floor((Date.now() - d.getTime()) / 1000));
    if (diff < 5) return "ahora mismo";
    if (diff < 60) return `hace ${diff} s`;
    if (diff < 3600) return `hace ${Math.floor(diff / 60)} min`;
    if (diff < 86400) return `hace ${Math.floor(diff / 3600)} h`;
    return `hace ${Math.floor(diff / 86400)} d`;
  }
  function esc(value) {
    if (value === null || value === undefined) return "";
    return String(value)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }
  function pnlClass(v) {
    if (!isNum(v) || Math.abs(v) < 1e-9) return "flat";
    return v > 0 ? "pos" : "neg";
  }
  function tooltipHtml(text) {
    const safe = esc(text || "");
    return `<button type="button" class="tip" aria-label="${safe}" data-tip="${safe}">?</button>`;
  }
  function scanLastText() {
    if (!state.data) return "—";
    const last = state.data.bot.last_scan_at || state.data.scan.last_scan_at;
    if (!last) return "Pendiente";
    return `${relativeTime(last)} · ${fmtTime(last)}`;
  }
  function scanNextText() {
    if (!state.data) return "—";
    const bot = state.data.bot;
    if (!bot.running) return "—";
    if (bot.paused) return "En pausa";
    if (!bot.next_scan_at) return bot.last_scan_at ? "Calculando…" : "Al arrancar";
    const next = toDate(bot.next_scan_at);
    if (!next) return "—";
    const secs = Math.ceil((next.getTime() - Date.now()) / 1000);
    if (secs <= 0) return "Ahora";
    if (secs < 60) return `en ${secs} s`;
    if (secs < 3600) return `en ${Math.floor(secs / 60)} min ${String(secs % 60).padStart(2, "0")} s`;
    return `en ${fmtDuration(secs)}`;
  }
  function updateScanCounters() {
    if (!state.data) return;
    const lastText = scanLastText();
    const nextText = scanNextText();
    const paused = !!state.data.bot.paused;
    $$("[data-scan-last]").forEach((el) => { el.textContent = lastText; });
    $$("[data-scan-next]").forEach((el) => {
      el.textContent = nextText;
      el.classList.toggle("paused-text", paused);
    });
  }
  function shortId(id) {
    if (!id) return "—";
    const s = String(id);
    return s.length > 16 ? `${s.slice(0, 8)}…${s.slice(-4)}` : s;
  }
  function arrowUp() {
    return '<svg viewBox="0 0 16 16" width="11" height="11" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 13V3M4 7l4-4 4 4"/></svg>';
  }
  function arrowDown() {
    return '<svg viewBox="0 0 16 16" width="11" height="11" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3v10M4 9l4 4 4-4"/></svg>';
  }
  function fmtPnlSigned(v, digits = 2) {
    if (!isNum(v)) return "—";
    return `${v > 0 ? "+" : v < 0 ? "−" : ""}${nf(digits, digits).format(Math.abs(v))} ${quoteAsset()}`;
  }
  function fmtMoneyQuote(v, quote, digits = 2) {
    if (!isNum(v)) return "—";
    return `${nf(digits, digits).format(v)} ${quote || quoteAsset()}`;
  }
  function fmtPnlSignedQuote(v, quote, digits = 2) {
    if (!isNum(v)) return "—";
    return `${v > 0 ? "+" : v < 0 ? "−" : ""}${nf(digits, digits).format(Math.abs(v))} ${quote || quoteAsset()}`;
  }
  function tradeQuote(t) {
    return t.quote_asset || (String(t.symbol || "").split("-")[1]) || quoteAsset();
  }

  // ---------- Tema ----------
  function initTheme() {
    let saved = null;
    try {
      saved = localStorage.getItem("pulso-theme");
    } catch (_) {}
    document.documentElement.dataset.theme = saved === "light" ? "light" : "dark";
  }
  function toggleTheme() {
    const next = document.documentElement.dataset.theme === "light" ? "dark" : "light";
    document.documentElement.dataset.theme = next;
    try {
      localStorage.setItem("pulso-theme", next);
    } catch (_) {}
    renderActiveView();
  }

  // ---------- Toast / exportación ----------
  let toastTimer = null;
  function showToast(message) {
    const el = $("#toast");
    el.textContent = message;
    el.classList.add("show");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.remove("show"), 2400);
  }
  function downloadFile(filename, content, type) {
    const blob = new Blob([content], { type });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
  function stamp() {
    const d = new Date();
    const p = (n) => String(n).padStart(2, "0");
    return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
  }
  function exportSnapshot() {
    if (!state.data) return;
    downloadFile(`pulso-snapshot-${stamp()}.json`, JSON.stringify(state.data, null, 2), "application/json");
    showToast("Snapshot JSON descargado");
  }
  function exportTradesCsv() {
    if (!state.data) return;
    const header = [
      "id", "symbol", "base_asset", "quote_asset", "exit_reason", "quantity", "entry_price", "exit_price",
      "quote_invested", "quote_received", "entry_fee_quote", "exit_fee_quote", "fees_quote",
      "gross_pnl_quote", "gross_pnl_pct", "net_pnl_quote", "net_pnl_pct",
      "opened_at", "closed_at", "duration_secs", "score", "entry_slippage_pct", "exit_slippage_pct",
      "entry_spread_pct", "exit_spread_pct", "entry_order_id", "exit_order_id",
    ];
    const rows = state.data.trades.map((t) => header.map((key) => {
      const v = key === "quote_asset" ? tradeQuote(t) : t[key];
      if (v === null || v === undefined) return "";
      const s = String(v);
      return /[",;\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
    }).join(","));
    downloadFile(`pulso-operaciones-${stamp()}.csv`, `\uFEFF${header.join(",")}\n${rows.join("\n")}\n`, "text/csv;charset=utf-8");
    showToast("CSV de operaciones descargado");
  }

  // ---------- Iconos / estados ----------
  function trendBadge(trend) {
    if (trend === "bullish") return '<span class="trend bullish">▲ Alcista</span>';
    if (trend === "bearish") return '<span class="trend bearish">▼ Bajista</span>';
    return '<span class="trend neutral">● Neutral</span>';
  }
  function exitReasonTag(reason, profitable = false) {
    if (reason === "trailing_stop") return '<span class="tag up">Trailing stop</span>';
    // Históricos anteriores a la etiqueta "trailing_stop": un stop en ganancia era trailing.
    if (reason === "stop_loss" && profitable) return '<span class="tag up">Trailing stop</span>';
    if (reason === "stop_loss") return '<span class="tag down">Stop loss</span>';
    if (reason === "take_profit") return '<span class="tag up">Take profit</span>';
    if (reason === "manual") return '<span class="tag warn">Cierre manual</span>';
    return `<span class="tag neutral">${esc(reason || "—")}</span>`;
  }
  function marketStatus(row) {
    if (row.filter) {
      switch (row.filter.status) {
        case "executed": return ["Ejecutada", "up"];
        case "accepted": return ["Aceptada", "accent"];
        case "rejected": return ["Rechazada", "warn"];
        case "buy_rejected": return ["Compra rechazada", "down"];
        default: return [row.filter.status || "Filtro", "neutral"];
      }
    }
    if (row.analysis_rejected) return ["Descartada", "warn"];
    if (row.analysis) return ["Analizada", "neutral"];
    if (row.candidate_at) return ["Candidata", "info"];
    return ["Sin analizar", "neutral"];
  }
  function statusTag(text, cls) {
    return `<span class="tag ${cls}">${esc(text)}</span>`;
  }
  function emptyState(title, text, icon = "inbox") {
    return `<div class="empty-state"><div class="empty-icon">${ICONS[icon] || ICONS.inbox}</div><strong>${esc(title)}</strong><p>${esc(text)}</p></div>`;
  }

  // ---------- Render global ----------
  function renderChrome() {
    const data = state.data;
    if (!data) return;
    const meta = VIEW_META[state.view] || VIEW_META.overview;
    const isLive = data.config.mode === "live";
    let eyebrow = meta[0];
    if (state.view === "positions" && isLive) eyebrow = "Cartera real";
    $("#page-eyebrow").textContent = eyebrow;
    $("#page-title").textContent = meta[1];
    document.title = `${meta[1]} · Pulso · ${isLive ? "Live" : "Paper"}`;

    const pill = $("#bot-pill");
    const paused = !!data.bot.paused;
    const offline = state.offline;
    pill.classList.toggle("running", !offline && !!data.bot.running && !paused);
    pill.classList.toggle("paused", !offline && !!data.bot.running && paused);
    pill.classList.toggle("stopped", offline || (!data.bot.running && !!data.bot.stopped_at));
    const pillText = offline
      ? "Sin conexión"
      : paused
        ? "Bot en pausa"
        : data.bot.running
          ? "Bot en marcha"
          : data.bot.stopped_at
            ? "Bot detenido"
            : "Esperando inicio";
    $("#bot-pill-text").textContent = pillText;
    pill.title = offline
      ? "Sin conexión con el bot; reintentando automáticamente"
      : paused && data.bot.paused_at
        ? `En pausa desde ${fmtDateTime(data.bot.paused_at)} · las posiciones abiertas siguen vigiladas`
        : data.bot.started_at ? `Iniciado ${fmtDateTime(data.bot.started_at)}` : "";

    const pauseBtn = $("#pause-btn");
    if (pauseBtn) {
      const busy = state.pauseBusy;
      pauseBtn.disabled = offline || !data.bot.running || busy;
      pauseBtn.classList.toggle("paused", paused);
      const pauseLabel = paused ? "Reanudar" : "Pausar";
      $("#pause-btn-text").textContent = busy ? (paused ? "Reanudando…" : "Pausando…") : pauseLabel;
      const pauseTitle = paused
        ? "Reanudar escaneos y compras nuevas: se fuerza un escaneo inmediato"
        : "Pausar escaneos y compras nuevas sin cerrar el proceso; las posiciones abiertas siguen vigiladas";
      pauseBtn.title = pauseTitle;
      pauseBtn.setAttribute("aria-label", pauseTitle);
      pauseBtn.setAttribute("aria-pressed", paused ? "true" : "false");
    }

    $("#exchange-chip").textContent = data.bot.exchange || "Bitvavo";
    const activeQuotes = (data.config && data.config.quote_assets) || data.bot.quote_assets || [data.bot.quote_asset || quoteAsset()];
    $("#quote-chip").textContent = activeQuotes.join(" · ");
    $("#quote-chip").title = `Cotizaciones activas: ${activeQuotes.join(", ")} · valoración en ${data.bot.quote_asset || quoteAsset()}`;
    $("#sidebar-fee").textContent = `${fmtPct(data.config.fee_pct, 2, false)} / lado`;

    const exchangeName = data.bot.exchange || "Bitvavo";
    const brandSub = $("#brand-sub");
    if (brandSub) brandSub.textContent = `${exchangeName} · ${isLive ? "Live" : "Paper"}`;
    const modeCard = $("#mode-card");
    if (modeCard) modeCard.classList.toggle("live", isLive);
    const modeTitle = $("#mode-title");
    if (modeTitle) modeTitle.textContent = isLive ? "Modo live (real)" : "Modo papel";
    const modeTag = $("#mode-tag");
    if (modeTag) {
      modeTag.textContent = isLive ? "DINERO REAL" : "SEGURO";
      modeTag.classList.toggle("live-tag", isLive);
    }
    const modeDesc = $("#mode-desc");
    if (modeDesc) modeDesc.textContent = isLive
      ? `Órdenes de mercado reales en ${exchangeName} con tu saldo real. Las comisiones salen de los fills.`
      : `Datos públicos reales de ${exchangeName}. Sin claves API, sin órdenes reales y sin dinero real.`;
    const footerMode = $("#footer-mode");
    if (footerMode) footerMode.textContent = isLive
      ? `Datos de ${exchangeName} · Ejecución real (modo live)`
      : `Datos públicos de ${exchangeName} · Ejecución simulada en papel`;
    const walletEyebrow = $("#wallet-eyebrow");
    if (walletEyebrow) walletEyebrow.textContent = isLive ? `Wallet real (${exchangeName})` : "Wallet simulada";
    const tradesSub = $("#trades-sub");
    if (tradesSub) tradesSub.textContent = isLive
      ? "PnL bruto, comisiones reales, PnL neto y deslizamiento de cada compra y venta real."
      : "PnL bruto, comisiones, PnL neto y deslizamiento de cada compra y venta simulada.";

    $("#nav-positions").textContent = String(data.positions.length);
    $("#nav-market").textContent = String(data.markets.length);
    $("#nav-trades").textContent = String(data.performance.total_trades);
    const errorCount = data.events.filter((e) => e.level === "error").length;
    const errBadge = $("#nav-errors");
    errBadge.textContent = errorCount > 99 ? "99+" : String(errorCount);
    errBadge.classList.toggle("hidden", errorCount === 0);

    $("#footer-session").textContent = `Sesión ${data.session.id}`;
    $("#footer-updated").textContent = `Último dato ${fmtDateTime(data.generated_at)}`;
    renderConnectionStatus();
    renderReconciliationStatus();

    $$(".nav-item").forEach((btn) => {
      const active = btn.dataset.view === state.view;
      btn.classList.toggle("active", active);
      if (active) btn.setAttribute("aria-current", "page");
      else btn.removeAttribute("aria-current");
    });
    $$(".view").forEach((section) => {
      section.classList.toggle("active", section.id === `view-${state.view}`);
    });
  }

  function renderConnectionStatus() {
    const conn = $("#conn-status");
    conn.classList.toggle("online", !state.offline);
    conn.classList.toggle("offline", state.offline);
    $("#conn-text").textContent = state.offline ? "Sin conexión" : "En directo";
    $("#offline-banner").classList.toggle("hidden", !state.offline);
    if (!state.data) {
      const pill = $("#bot-pill");
      const pillText = $("#bot-pill-text");
      if (pill) pill.classList.toggle("stopped", state.offline);
      if (pillText) pillText.textContent = state.offline ? "Sin conexión" : "Cargando…";
      if (pill) pill.title = state.offline ? "Sin conexión con el bot; reintentando automáticamente" : "";
    }
    updateAgo();
  }

  function renderReconciliationStatus() {
    const banner = $("#reconcile-banner");
    if (!banner) return;
    const rec = state.data && state.data.reconciliation;
    const visible = !!rec && rec.enabled && rec.blocked;
    banner.classList.toggle("hidden", !visible);
    if (!visible) return;
    const issues = Array.isArray(rec.issues) ? rec.issues.filter(Boolean) : [];
    const pending = !rec.checked_at;
    const title = $("#reconcile-banner-title");
    const text = $("#reconcile-banner-text");
    const shown = issues.slice(0, 3).join(" · ");
    const more = issues.length > 3 ? ` · y ${issues.length - 3} motivos más` : "";
    if (title) title.textContent = pending ? "Reconciliación live pendiente" : "Reconciliación live: compras bloqueadas";
    if (text) {
      text.textContent = `${shown || "Las posiciones locales no coinciden con la cuenta de Bitvavo."}${more}${pending ? "" : " · Ventas y cierre manual siguen activos."}`;
    }
  }

  function updateAgo() {
    const connSub = $("#conn-sub");
    if (!connSub) return;
    if (state.offline) {
      connSub.textContent = "Reintentando conexión…";
    } else if (state.lastFetch) {
      const secs = Math.max(0, Math.floor((Date.now() - state.lastFetch) / 1000));
      connSub.textContent = secs < 2 ? "Datos en vivo" : `Actualizado hace ${secs} s`;
    } else {
      connSub.textContent = "Esperando datos del bot";
    }
  }

  function renderActiveView() {
    if (!state.data) return;
    switch (state.view) {
      case "overview": renderOverview(); break;
      case "positions": renderPositionsView(); break;
      case "market": renderMarket(); break;
      case "trades": renderTrades(); break;
      case "learning": renderLearning(); break;
      case "api": renderApi(); break;
      case "events": renderEvents(); break;
      case "config": renderConfig(); renderLiveSettings(); renderPaperSettings(); renderExchangesManager(); break;
      case "help": renderHelp(); break;
      default: break;
    }
    updateScanCounters();
  }

  // ---------- Resumen ----------
  function renderOverview() {
    const data = state.data;
    const perf = data.performance;
    const quote = data.wallet.quote_asset;
    const bot = data.bot;

    const hero = $("#hero-card");
    const pnlCls = pnlClass(perf.total_pnl_net);
    const posTag = perf.open_positions > 0
      ? `<span class="tag accent">${perf.open_positions} ${perf.open_positions === 1 ? "posición abierta" : "posiciones abiertas"}</span>`
      : '<span class="tag neutral">Sin posiciones abiertas</span>';
    hero.innerHTML = `
      <div class="hero-top">
        <div class="hero-label">${ICONS.wallet} Capital total <span class="dot-sep"></span> ${esc(quote)}</div>
        ${posTag}
      </div>
      <div class="hero-value">${fmtNum(perf.equity, 2, 2)} <small>${esc(quote)}</small></div>
      <div class="hero-delta">
        <span class="delta-pill ${pnlCls === "pos" ? "up" : pnlCls === "neg" ? "down" : "flat"}">${pnlCls === "pos" ? arrowUp() : pnlCls === "neg" ? arrowDown() : ""} ${fmtPnlSigned(perf.total_pnl_net)} (${fmtPct(perf.total_return_pct, 2, true)})</span>
        <span class="hero-sub">desde el inicio · realizado + abierto neto de comisión de entrada</span>
      </div>
      <div class="hero-metrics">
        <div class="hero-metric"><span>Saldo disponible</span><strong>${fmtMoney(perf.cash)}</strong></div>
        <div class="hero-metric"><span>En posiciones</span><strong>${fmtMoney(perf.positions_value)}</strong></div>
        <div class="hero-metric"><span>PnL de hoy</span><strong class="${pnlClass(perf.today_pnl_net)}">${fmtPnlSigned(perf.today_pnl_net)}</strong></div>
      </div>
      <div class="hero-foot">
        <span>Capital inicial ${fmtMoney(perf.starting_balance)}</span>
        <span>${bot.started_at ? `Sesión iniciada ${esc(fmtDateTime(bot.started_at))}` : "Esperando inicio del bot"}</span>
      </div>`;

    const scan = data.scan;
    const isLive = data.config.mode === "live";
    const lastError = bot.last_error
      ? `<div class="session-row"><span class="label">Último error</span><span class="value bad" title="${esc(bot.last_error.summary)}">${esc(shortText(bot.last_error.summary, 46))}<br><small class="muted">${esc(relativeTime(bot.last_error.ts))} · ${esc(AGENT_LABELS[bot.last_error.agent] || bot.last_error.agent)}</small></span></div>`
      : '<div class="session-row"><span class="label">Errores</span><span class="value good">Sin errores registrados</span></div>';
    const rec = data.reconciliation;
    const recIssues = rec && Array.isArray(rec.issues) ? rec.issues : [];
    const reconciliationRow = rec && rec.enabled
      ? rec.blocked
        ? `<div class="session-row"><span class="label">Reconciliación live</span><span class="value bad" title="${esc(recIssues.join(" · "))}">Compras bloqueadas${rec.checked_at ? ` · ${esc(relativeTime(rec.checked_at))}` : ""}<br><small class="muted">${esc(shortText(recIssues[0] || "Comprobando la cuenta en Bitvavo…", 46))}</small></span></div>`
        : `<div class="session-row"><span class="label">Reconciliación live</span><span class="value good">Correcta${rec.checked_at ? ` · ${esc(relativeTime(rec.checked_at))}` : ""}</span></div>`
      : "";
    const risk = data.risk || {};
    const riskRow = risk.auto_pause_reason
      ? `<div class="session-row"><span class="label">Riesgo</span><span class="value bad" title="${esc(risk.auto_pause_reason)}">Pausa automática activa<br><small class="muted">${esc(shortText(risk.auto_pause_reason, 46))}</small></span></div>`
      : "";
    const protectionRow = `<div class="session-row"><span class="label">Protección</span><span class="value">Stops del bot (no nativos)<br><small class="muted">Si el bot o internet se caen, no hay stop en Bitvavo.</small></span></div>`;
    $("#session-card").innerHTML = `
      <div class="session-head">
        <div>
          <div class="eyebrow">Entorno</div>
          <h2>Estado de la sesión</h2>
        </div>
        <span class="tag ${bot.paused ? "warn" : bot.running ? "up" : "neutral"}">${bot.paused ? "En pausa" : bot.running ? "En marcha" : bot.stopped_at ? "Detenido" : "Inicializando"}</span>
      </div>
      <div class="session-list">
        <div class="session-row"><span class="label">Mercado</span><span class="value">${esc(bot.exchange)} · modo ${isLive ? "live (real)" : "papel"}</span></div>
        <div class="session-row"><span class="label">Pares rastreados</span><span class="value">${bot.tracked_symbols} pares (${esc(((data.config && data.config.quote_assets) || [bot.quote_asset]).join(", "))})</span></div>
        <div class="session-row"><span class="label">Comisión ${isLive ? "estimada" : "simulada"}</span><span class="value">${fmtPct(bot.fee_pct, 2, false)} por lado</span></div>
        <div class="session-row"><span class="label">Último escaneo</span><span class="value" data-scan-last>${esc(scanLastText())}</span></div>
        <div class="session-row"><span class="label">Próximo escaneo</span><span class="value" data-scan-next>${esc(scanNextText())}</span></div>
        <div class="session-row"><span class="label">Análisis</span><span class="value">${esc(data.config.analysis_interval)} · ${data.config.analysis_candles} velas</span></div>
        <div class="session-row"><span class="label">Posiciones</span><span class="value">${data.positions.length} / ${data.config.max_open_positions} máx.</span></div>
        <div class="session-row"><span class="label">Último latido</span><span class="value">${bot.last_heartbeat_at ? esc(relativeTime(bot.last_heartbeat_at)) : "—"}</span></div>
        ${reconciliationRow}
        ${riskRow}
        ${protectionRow}
        ${lastError}
      </div>`;

    const tradeCount = perf.total_trades;
    const kpis = [
      {
        label: "PnL realizado neto",
        icon: ICONS.trendUp,
        cls: pnlClass(perf.realized_pnl_net) === "neg" ? "red" : "green",
        value: fmtPnlSigned(perf.realized_pnl_net),
        valueCls: pnlClass(perf.realized_pnl_net),
        sub: `${perf.wins} ganadoras · ${perf.losses} perdedoras de ${tradeCount} operaciones`,
      },
      {
        label: "PnL abierto (neto)",
        icon: ICONS.activity,
        cls: pnlClass(perf.unrealized_pnl_net) === "neg" ? "red" : "blue",
        value: fmtPnlSigned(perf.unrealized_pnl_net),
        valueCls: pnlClass(perf.unrealized_pnl_net),
        sub: `Si se cierra ahora: ${fmtPnlSigned(perf.unrealized_if_closed_net)} · bruto ${fmtPnlSigned(perf.unrealized_pnl_gross)}`,
      },
      {
        label: "Tasa de acierto",
        icon: ICONS.target,
        cls: "blue",
        value: tradeCount > 0 ? `${fmtNum(perf.win_rate_pct, 1, 1)} %` : "—",
        valueCls: "",
        sub: tradeCount > 0 ? `Expectativa ${fmtPnlSigned(perf.expectancy_quote, 2)} por operación` : "Aún no hay operaciones cerradas",
      },
      {
        label: "Comisiones pagadas",
        icon: ICONS.receipt,
        cls: "amber",
        value: fmtMoney(perf.total_fees_quote, 4),
        valueCls: "",
        sub: "Entradas y salidas ejecutadas; incluye entradas abiertas",
      },
    ];
    $("#kpi-grid").innerHTML = kpis.map((k) => `
      <article class="card kpi-card">
        <div class="kpi-top"><span class="kpi-label">${esc(k.label)}</span><span class="kpi-icon ${k.cls}">${k.icon}</span></div>
        <div class="kpi-value ${k.valueCls}">${esc(k.value)}</div>
        <div class="kpi-sub">${esc(k.sub)}</div>
      </article>`).join("");

    renderEquityChart(data);

    const pfText = perf.profit_factor === null ? (perf.wins > 0 ? "∞" : "—") : fmtNum(perf.profit_factor, 2, 2);
    const perfRows = [
      ["Profit factor", pfText, ""],
      ["Expectativa por operación", tradeCount > 0 ? fmtPnlSigned(perf.expectancy_quote, 2) : "—", pnlClass(perf.expectancy_quote)],
      ["Mejor operación", perf.best_trade_quote === null ? "—" : fmtPnlSigned(perf.best_trade_quote, 2), pnlClass(perf.best_trade_quote)],
      ["Peor operación", perf.worst_trade_quote === null ? "—" : fmtPnlSigned(perf.worst_trade_quote, 2), pnlClass(perf.worst_trade_quote)],
      ["Drawdown máximo", fmtPct(perf.max_drawdown_pct, 2, false), ""],
      ["Drawdown actual", fmtPct(perf.current_drawdown_pct, 2, false), ""],
      ["Exposición", fmtPct(perf.exposure_pct, 2, false), ""],
      ["PnL abierto si cierra ahora", fmtPnlSigned(perf.unrealized_if_closed_net, 2), pnlClass(perf.unrealized_if_closed_net)],
      ["PnL bruto abierto", fmtPnlSigned(perf.unrealized_pnl_gross, 2), pnlClass(perf.unrealized_pnl_gross)],
    ];
    const totalClosed = perf.wins + perf.losses;
    const winW = totalClosed > 0 ? (perf.wins / totalClosed) * 100 : 0;
    const lossW = totalClosed > 0 ? (perf.losses / totalClosed) * 100 : 0;
    $("#performance-card").innerHTML = `
      <div class="card-head">
        <div><div class="eyebrow">Métricas</div><h2>Rendimiento</h2></div>
        <span class="tag ${tradeCount > 0 ? "accent" : "neutral"}">${tradeCount} ${tradeCount === 1 ? "operación" : "operaciones"}</span>
      </div>
      <div class="perf-list">
        ${perfRows.map(([label, value, cls]) => `<div class="perf-row"><span class="label">${esc(label)}</span><span class="value ${cls}">${esc(value)}</span></div>`).join("")}
      </div>
      <div class="perf-foot">
        <div class="winloss-bar" aria-label="${perf.wins} ganadoras y ${perf.losses} perdedoras">
          <span class="seg-win" style="width:${winW}%"></span>
          <span class="seg-loss" style="width:${lossW}%"></span>
        </div>
        <div class="winloss-labels"><span>${perf.wins} ganadoras</span><span>${perf.losses} perdedoras</span></div>
      </div>`;

    $("#overview-positions").innerHTML = data.positions.length
      ? data.positions.map((p) => positionCard(p)).join("")
      : emptyState("Sin posiciones abiertas", "El bot está vigilando el mercado. Cuando el analizador y el filtro encuentren una oportunidad válida, la compra aparecerá aquí con su stop, objetivo y coste real.", "activity");
    ensurePositionHistories(data.positions);
  }

  function shortText(text, max) {
    const s = String(text || "");
    return s.length > max ? `${s.slice(0, max - 1)}…` : s;
  }

  // ---------- Gráfica ----------
  function cssVar(name, fallback) {
    const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return v || fallback;
  }

  function renderEquityChart(data) {
    const wrap = $("#equity-chart");
    const meta = $("#chart-meta");
    const all = data.equity_curve || [];
    let points = all;
    if (state.chartRange !== "all") {
      const cutoff = Date.now() - (state.chartRange === "1h" ? 3600e3 : 86400e3);
      points = all.filter((p) => new Date(p.ts).getTime() >= cutoff);
      if (points.length === 0 && all.length > 0) points = [all[all.length - 1]];
    }
    const equitySum = points.reduce((sum, p) => sum + (Number(p.equity) || 0), 0);
    const chartKey = `${state.chartRange}|${points.length}|${equitySum.toFixed(6)}|${points[0] ? `${points[0].ts}:${points[0].equity}` : ""}|${points.length ? `${points[points.length - 1].ts}:${points[points.length - 1].equity}` : ""}|${document.documentElement.dataset.theme || ""}`;
    if (chartKey === state.chartCacheKey && wrap.innerHTML) return;
    state.chartCacheKey = chartKey;
    if (!points.length) {
      wrap.innerHTML = `<div class="chart-empty"><strong>Sin datos todavía</strong><span>La curva aparecerá cuando el bot registre el primer punto de capital.</span></div>`;
      meta.textContent = "";
      return;
    }
    let series = points.map((p) => ({ ...p, t: new Date(p.ts).getTime(), e: Number(p.equity) })).filter((p) => Number.isFinite(p.t) && Number.isFinite(p.e));
    if (!series.length) {
      wrap.innerHTML = `<div class="chart-empty"><strong>Sin datos válidos</strong></div>`;
      return;
    }
    const actualPoints = series.length;
    if (series.length === 1) {
      series = [{ ...series[0], t: series[0].t - 60_000 }, series[0]];
    }
    const W = 860, H = 292;
    const pad = { l: 60, r: 18, t: 20, b: 34 };
    const plotW = W - pad.l - pad.r;
    const plotH = H - pad.t - pad.b;
    const minT = series[0].t, maxT = series[series.length - 1].t;
    const spanT = Math.max(1, maxT - minT);
    let minE = Math.min(...series.map((p) => p.e));
    let maxE = Math.max(...series.map((p) => p.e));
    let margin = (maxE - minE) * 0.14;
    const floor = Math.max(0.25, Math.abs(minE) * 0.0006);
    if (margin < floor) margin = floor;
    minE -= margin;
    maxE += margin;
    const x = (t) => pad.l + ((t - minT) / spanT) * plotW;
    const y = (e) => pad.t + (1 - (e - minE) / (maxE - minE)) * plotH;

    const muted = cssVar("--muted", "#8e9eb8");
    const faint = cssVar("--faint", "#64748b");
    const border = cssVar("--border", "rgba(148,163,184,.14)");
    const accent = cssVar("--accent", "#8b7cff");
    const accent2 = cssVar("--accent-2", "#3ae0b5");
    const surface = cssVar("--surface-solid", "#111827");
    const text = cssVar("--text", "#eef2fb");

    const linePath = series.map((p, i) => `${i === 0 ? "M" : "L"}${x(p.t).toFixed(2)},${y(p.e).toFixed(2)}`).join(" ");
    const baseline = pad.t + plotH;
    const areaPath = `${linePath} L${x(series[series.length - 1].t).toFixed(2)},${baseline} L${x(series[0].t).toFixed(2)},${baseline} Z`;

    const gridLines = [];
    const yTicks = 4;
    for (let i = 0; i <= yTicks; i++) {
      const val = maxE - (i / yTicks) * (maxE - minE);
      const yy = pad.t + (i / yTicks) * plotH;
      const decimals = (maxE - minE) >= 20 ? 0 : 2;
      gridLines.push(`<line x1="${pad.l}" x2="${W - pad.r}" y1="${yy.toFixed(1)}" y2="${yy.toFixed(1)}" stroke="${border}" stroke-width="1" stroke-dasharray="${i === yTicks ? "0" : "3 5"}"/>`);
      gridLines.push(`<text x="${pad.l - 10}" y="${(yy + 4).toFixed(1)}" text-anchor="end" fill="${faint}" font-size="10.5" font-family="Inter, system-ui, sans-serif" style="font-variant-numeric: tabular-nums">${esc(fmtNum(val, decimals, decimals))}</text>`);
    }
    const xTicks = 4;
    const useTime = spanT <= 36 * 3600 * 1000;
    for (let i = 0; i <= xTicks; i++) {
      const t = minT + (i / xTicks) * spanT;
      const xx = pad.l + (i / xTicks) * plotW;
      const d = new Date(t);
      const label = useTime
        ? new Intl.DateTimeFormat("es-ES", { hour: "2-digit", minute: "2-digit" }).format(d)
        : new Intl.DateTimeFormat("es-ES", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" }).format(d);
      const anchor = i === 0 ? "start" : i === xTicks ? "end" : "middle";
      gridLines.push(`<text x="${xx.toFixed(1)}" y="${H - 9}" text-anchor="${anchor}" fill="${faint}" font-size="10.5" font-family="Inter, system-ui, sans-serif">${esc(label)}</text>`);
    }

    const last = series[series.length - 1];
    const lastX = x(last.t), lastY = y(last.e);
    const gradId = `eqGrad-${Date.now()}`;
    wrap.innerHTML = `
      <div class="chart-tooltip" id="chart-tooltip"></div>
      <svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Curva de capital de la sesión">
        <defs>
          <linearGradient id="${gradId}" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="${accent}" stop-opacity="0.34"/>
            <stop offset="70%" stop-color="${accent}" stop-opacity="0.07"/>
            <stop offset="100%" stop-color="${accent}" stop-opacity="0"/>
          </linearGradient>
        </defs>
        ${gridLines.join("")}
        <path d="${areaPath}" fill="url(#${gradId})"/>
        <path d="${linePath}" fill="none" stroke="${accent}" stroke-width="2.4" stroke-linejoin="round" stroke-linecap="round"/>
        <circle cx="${lastX.toFixed(2)}" cy="${lastY.toFixed(2)}" r="9" fill="${accent}" opacity="0.16"/>
        <circle cx="${lastX.toFixed(2)}" cy="${lastY.toFixed(2)}" r="4.2" fill="${accent}" stroke="${surface}" stroke-width="2"/>
        <rect x="${pad.l}" y="${pad.t}" width="${plotW}" height="${plotH}" fill="transparent" data-hover-zone="true"/>
      </svg>`;

    meta.textContent = `${actualPoints} punto${actualPoints === 1 ? "" : "s"} · último ${fmtDateTime(last.ts)}`;
    const svg = wrap.querySelector("svg");
    const tooltip = $("#chart-tooltip", wrap);
    if (!svg || !tooltip) return;
    svg.addEventListener("mousemove", (event) => {
      const rect = svg.getBoundingClientRect();
      if (!rect.width) return;
      const vx = ((event.clientX - rect.left) / rect.width) * W;
      let best = 0, bestDist = Infinity;
      series.forEach((p, i) => {
        const dist = Math.abs(x(p.t) - vx);
        if (dist < bestDist) { bestDist = dist; best = i; }
      });
      const p = series[best];
      const px = (x(p.t) / W) * rect.width;
      const py = (y(p.e) / H) * rect.height;
      const left = Math.min(Math.max(px, 104), Math.max(104, rect.width - 104));
      tooltip.style.left = `${left}px`;
      tooltip.style.top = `${py}px`;
      const above = py > rect.height * 0.58;
      tooltip.style.transform = above ? "translate(-50%, calc(-100% - 14px))" : "translate(-50%, 14px)";
      tooltip.innerHTML = `
        <div class="tt-time">${esc(fmtDateTime(p.ts))}</div>
        <div class="tt-row"><span>Capital</span><strong>${esc(fmtMoney(p.equity))}</strong></div>
        <div class="tt-row"><span>Efectivo</span><strong>${esc(fmtMoney(p.cash))}</strong></div>
        <div class="tt-row"><span>En posiciones</span><strong>${esc(fmtMoney(p.positions_value))}</strong></div>
        <div class="tt-row"><span>Realizado</span><strong>${esc(fmtPnlSigned(p.realized_pnl_net))}</strong></div>
        <div class="tt-row"><span>Abiertas</span><strong>${esc(String(p.open_positions))}</strong></div>`;
      tooltip.classList.add("visible");
    });
    svg.addEventListener("mouseleave", () => tooltip.classList.remove("visible"));
  }

  // ---------- Posiciones ----------
  function positionCard(p) {
    const pq = p.quote_asset || quoteAsset();
    const cls = pnlClass(p.unrealized_pnl_net);
    const pctCls = pnlClass(p.unrealized_pnl_pct);
    const left = Math.min(100, Math.max(0, Number(p.range_position_pct) || 0));
    const targetSpan = p.take_profit - p.entry_price;
    const targetProgress = (isNum(p.mark_price) && isNum(p.entry_price) && isNum(p.take_profit) && targetSpan > 0)
      ? ((p.mark_price - p.entry_price) / targetSpan) * 100
      : null;
    const base = p.base_asset || "";
    const closing = state.closingPositions.has(p.symbol);
    const closeHint = state.data.config.mode === "live"
      ? "Envía una orden de venta real a mercado en Bitvavo"
      : "Simula una venta a mercado con el precio actual";
    const marketUrl = `https://account.bitvavo.com/markets/${encodeURIComponent(p.symbol)}`;
    const deltaPct = (v) => (isNum(v) ? fmtPct(v, 2, false) : "—");
    const reasons = (p.reasons || []).slice(0, 3).map((r) => `<div class="pos-reason">${esc(r)}</div>`).join("");
    return `
      <article class="card position-card">
        <div class="pos-head">
          <div class="pos-title">
            <span class="pos-coin">${esc(base.slice(0, 4) || "?")}</span>
            <div>
              <strong>${esc(p.symbol)}</strong>
              <small>Score ${fmtNum(p.score, 1, 1)} · abierta ${esc(relativeTime(p.opened_at))}</small>
            </div>
          </div>
          <div class="pos-pnl">
            <div class="value ${cls}">${esc(fmtPnlSignedQuote(p.unrealized_pnl_net, pq))}</div>
            <div class="pct ${pctCls}">${esc(fmtPct(p.unrealized_pnl_pct, 2, true))}</div>
          </div>
        </div>
        <div class="pos-prices">
          <div class="pos-price pos-price-market">
            <span class="pos-price-label">Mercado</span>
            <strong>${fmtPrice(p.mark_price)}</strong>
            <small>${esc(pq)} · ${esc(relativeTime(p.mark_updated_at))}</small>
          </div>
          <div class="pos-price pos-price-entry">
            <span class="pos-price-label">Entrada</span>
            <strong>${fmtPrice(p.entry_price)}</strong>
            <small>${esc(pq)} · precio de compra</small>
          </div>
          <div class="pos-price pos-price-target">
            <span class="pos-price-label">Objetivo</span>
            <strong>${fmtPrice(p.take_profit)}</strong>
            <small>${esc(pq)} · precio de venta</small>
          </div>
        </div>
        <div class="pos-chart-block">
          <div class="pos-chart" data-pos-chart="${esc(p.symbol)}">${positionChartHtml(p)}</div>
        </div>
        <div class="pos-range">
          <div class="pos-range-track"><span class="pos-range-marker" style="left:${left}%"></span></div>
          <div class="pos-range-labels">
            <div><span>Stop</span><strong>${fmtPrice(p.stop_loss)} <span class="muted">(${esc(deltaPct(Math.abs(p.distance_to_stop_pct)))} de colchón)</span></strong></div>
            <div class="center" title="Posición del precio actual dentro del tramo entre el stop y el objetivo: (mercado − stop) / (objetivo − stop)"><span>Posición entre stop y objetivo</span><strong>${fmtPct(p.range_position_pct, 0, 0)}</strong></div>
            <div class="right"><span>Falta hasta el objetivo</span><strong>${esc(deltaPct(Math.abs(p.distance_to_take_profit_pct)))} <span class="muted">restante</span></strong></div>
          </div>
          <div class="pos-progress" title="Parte del camino entre la entrada y el objetivo que ya ha recorrido el precio: (mercado − entrada) / (objetivo − entrada)">
            <div>
              <span>Avance desde la entrada al objetivo</span>
              <small>Porcentaje del camino hasta el objetivo</small>
            </div>
            <strong class="${pnlClass(targetProgress)}">${esc(fmtPct(targetProgress, 0, false))}</strong>
          </div>
        </div>
        <div class="pos-metrics">
          <div class="pos-metric"><span>Cantidad</span><strong>${fmtQty(p.quantity)} ${esc(base)}</strong></div>
          <div class="pos-metric"><span>Valor mercado</span><strong>${fmtMoneyQuote(p.market_value, pq)}</strong></div>
          <div class="pos-metric"><span>Invertido</span><strong>${fmtMoneyQuote(p.quote_invested, pq, 4)}</strong></div>
          <div class="pos-metric"><span>Comisión entrada</span><strong>${fmtMoneyQuote(p.entry_fee_quote, pq, 4)}</strong></div>
          <div class="pos-metric"><span>Comisión salida est.</span><strong>${fmtMoneyQuote(p.estimated_exit_fee_quote, pq, 4)}</strong></div>
          <div class="pos-metric"><span>Si cierra ahora (neto)</span><strong class="${pnlClass(p.unrealized_if_closed_net)}">${esc(fmtPnlSignedQuote(p.unrealized_if_closed_net, pq))}</strong></div>
          <div class="pos-metric"><span>Deslizamiento</span><strong>${fmtPct(p.entry_slippage_pct, 3, true)}</strong></div>
          <div class="pos-metric"><span>Spread entrada</span><strong>${fmtPct(p.entry_spread_pct, 3, false)}</strong></div>
          <div class="pos-metric"><span>Máximo favorable</span><strong>${fmtPrice(p.highest_price)}</strong></div>
          <div class="pos-metric"><span>Trailing stop</span><strong>${p.trailing_stop_pct > 0 ? `${fmtPct(p.trailing_stop_pct, 2, false)} · BE ${fmtNum(p.breakeven_at_r, 2, 2)}R` : "Desactivado"}</strong></div>
          <div class="pos-metric"><span>Riesgo inicial</span><strong>${fmtMoneyQuote(p.initial_risk_quote, pq)}</strong></div>
        </div>
        ${reasons ? `<div class="pos-reasons">${reasons}</div>` : ""}
        <div class="pos-foot">
          <div class="pos-foot-meta">
            <span title="Orden de entrada ${esc(p.entry_order_id)}">Orden <span class="mono">${esc(shortId(p.entry_order_id))}</span></span>
            <span>Duración ${esc(fmtDuration(p.duration_secs))}</span>
          </div>
          <div class="pos-actions">
            <a class="btn pos-external-link" href="${esc(marketUrl)}" target="_blank" rel="noopener noreferrer" title="Ver la cotización de ${esc(p.symbol)} en Bitvavo (se abre en otra pestaña)">Ver cotización <span aria-hidden="true">↗</span></a>
            <button class="btn btn-close-position" type="button" data-close-position="${esc(p.symbol)}" title="${esc(closeHint)}" aria-label="Cerrar ${esc(p.symbol)} manualmente" ${closing ? "disabled" : ""}>${closing ? "Cerrando…" : "Cerrar posición"}</button>
          </div>
        </div>
      </article>`;
  }

  // ---------- Gráfico de evolución por posición ----------
  function positionChartTimeLabel(ms, spanMs) {
    const opts = spanMs <= 36 * 3600 * 1000
      ? { hour: "2-digit", minute: "2-digit" }
      : { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" };
    return new Intl.DateTimeFormat("es-ES", opts).format(new Date(ms));
  }

  function positionChartHtml(p) {
    const entry = Number(p.entry_price);
    const mark = Number(p.mark_price);
    const openedMs = new Date(p.opened_at).getTime();
    if (!Number.isFinite(openedMs) || !isNum(entry) || entry <= 0) {
      return '<div class="pos-chart-empty">No hay datos suficientes para dibujar la evolución.</div>';
    }
    const cached = state.positionHistory.get(p.symbol);
    if (!cached) {
      return '<div class="pos-chart-empty">Cargando evolución desde la compra…</div>';
    }
    const now = Date.now();
    let series = [{ t: openedMs, p: entry }];
    for (const point of cached.points || []) {
      const t = Number(point.t);
      const price = Number(point.p);
      if (Number.isFinite(t) && Number.isFinite(price) && price > 0 && t > openedMs && t <= now + 60000) {
        series.push({ t, p: price });
      }
    }
    if (isNum(mark) && mark > 0) series.push({ t: Math.max(now, openedMs + 1), p: mark });
    series.sort((a, b) => a.t - b.t);
    let previousT = null;
    series = series.filter((point) => {
      if (point.t === previousT) return false;
      previousT = point.t;
      return true;
    });
    if (series.length === 1) series.push({ t: series[0].t + 60000, p: series[0].p });

    const MAX_POINTS = 160;
    let renderSeries = series;
    if (renderSeries.length > MAX_POINTS) {
      const step = (renderSeries.length - 1) / (MAX_POINTS - 1);
      renderSeries = Array.from({ length: MAX_POINTS }, (_, i) => renderSeries[Math.round(i * step)]);
    }
    const W = 360, H = 128;
    const pad = { l: 8, r: 8, t: 14, b: 22 };
    const plotW = W - pad.l - pad.r;
    const plotH = H - pad.t - pad.b;
    const minT = openedMs;
    const maxT = Math.max(now, openedMs + 60000, series[series.length - 1].t);
    const prices = renderSeries.map((point) => point.p);
    let minP = Math.min(entry, ...prices);
    let maxP = Math.max(entry, ...prices);
    const priceSpan = maxP - minP;
    const margin = priceSpan > 0 ? priceSpan * 0.12 : Math.max(entry * 0.002, 1e-12);
    minP -= margin;
    maxP += margin;
    const x = (t) => pad.l + ((t - minT) / Math.max(1, maxT - minT)) * plotW;
    const y = (price) => pad.t + (1 - (price - minP) / (maxP - minP)) * plotH;

    const linePath = renderSeries.map((point, i) => `${i === 0 ? "M" : "L"}${x(point.t).toFixed(2)},${y(point.p).toFixed(2)}`).join(" ");
    const baseline = pad.t + plotH;
    const areaPath = `${linePath} L${x(renderSeries[renderSeries.length - 1].t).toFixed(2)},${baseline} L${x(renderSeries[0].t).toFixed(2)},${baseline} Z`;
    const last = series[series.length - 1];
    const lastX = x(last.t), lastY = y(last.p);
    const tone = last.p >= entry ? "up" : "down";
    const entryY = y(entry);
    const entryLabelY = entryY < pad.t + 13 ? entryY + 12 : entryY - 4;
    const grid = [pad.t, pad.t + plotH / 2, baseline]
      .map((yy) => `<line class="pos-chart-grid" x1="${pad.l}" x2="${W - pad.r}" y1="${yy.toFixed(1)}" y2="${yy.toFixed(1)}"/>`)
      .join("");
    const spanMs = Math.max(1, maxT - minT);
    const startLabel = positionChartTimeLabel(minT, spanMs);
    const endLabel = positionChartTimeLabel(maxT, spanMs);
    const svg = `
      <svg class="pos-chart-svg" viewBox="0 0 ${W} ${H}" role="img" aria-label="Evolución de ${esc(p.symbol)} desde la compra">
        <title>${esc(p.symbol)}: entrada ${esc(fmtPrice(entry))}, ahora ${isNum(mark) ? esc(fmtPrice(mark)) : "—"}</title>
        ${grid}
        <path class="pos-chart-area ${tone}" d="${areaPath}"/>
        <path class="pos-chart-line ${tone}" d="${linePath}"/>
        <line class="pos-chart-entry" x1="${pad.l}" x2="${W - pad.r}" y1="${entryY.toFixed(2)}" y2="${entryY.toFixed(2)}"/>
        <text class="pos-chart-entry-label" x="${(pad.l + 3).toFixed(1)}" y="${entryLabelY.toFixed(1)}">Entrada ${esc(fmtPrice(entry))}</text>
        <circle class="pos-chart-dot ${tone}" cx="${lastX.toFixed(2)}" cy="${lastY.toFixed(2)}" r="3.4"/>
        <text class="pos-chart-label" x="${pad.l}" y="${H - 5}" text-anchor="start">${esc(startLabel)}</text>
        <text class="pos-chart-label" x="${W - pad.r}" y="${H - 5}" text-anchor="end">${esc(endLabel)}</text>
      </svg>`;
    const deltaPct = isNum(mark) && entry > 0 ? ((mark - entry) / entry) * 100 : NaN;
    const statusParts = [];
    if (cached.interval) statusParts.push(`velas ${cached.interval}`);
    if (cached.degraded) statusParts.push((cached.points || []).length ? "histórico parcial" : "histórico no disponible");
    return `
      <div class="pos-chart-head">
        <span class="label">Evolución desde la compra</span>
        <span class="delta ${pnlClass(deltaPct)}">${isNum(deltaPct) ? esc(fmtPct(deltaPct, 2, true)) : "—"}</span>
      </div>
      ${svg}
      <div class="pos-chart-foot">
        <span>Compra ${esc(fmtPrice(entry))}</span>
        <span>Ahora ${isNum(mark) ? esc(fmtPrice(mark)) : "—"}</span>
        <span title="${esc(cached.error || "")}">${esc(statusParts.join(" · ") || "—")}</span>
      </div>`;
  }

  function ensurePositionHistories(positions) {
    const active = new Set(positions.map((p) => p.symbol));
    for (const symbol of [...state.positionHistory.keys()]) {
      if (!active.has(symbol)) state.positionHistory.delete(symbol);
    }
    const now = Date.now();
    for (const p of positions) {
      const cached = state.positionHistory.get(p.symbol);
      if (cached && cached.openedAt === p.opened_at && now - cached.fetchedAt < 30000) continue;
      if (state.positionHistoryLoading.has(p.symbol)) continue;
      fetchPositionHistory(p);
    }
  }

  async function fetchPositionHistory(p) {
    const symbol = p.symbol;
    const openedAt = p.opened_at;
    state.positionHistoryLoading.add(symbol);
    try {
      const response = await apiFetch(`/api/positions/history?symbol=${encodeURIComponent(symbol)}`, { cache: "no-store" });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      const data = JSON.parse(text);
      state.positionHistory.set(symbol, {
        openedAt,
        fetchedAt: Date.now(),
        points: Array.isArray(data.points) ? data.points : [],
        interval: String(data.interval || ""),
        degraded: !!data.degraded,
        error: data.error ? String(data.error) : "",
      });
    } catch (error) {
      const previous = state.positionHistory.get(symbol);
      const sameOpening = previous && previous.openedAt === openedAt;
      state.positionHistory.set(symbol, {
        openedAt,
        fetchedAt: Date.now(),
        points: sameOpening ? previous.points : [],
        interval: sameOpening ? previous.interval : "",
        degraded: true,
        error: error instanceof Error && error.message ? error.message : "Error de conexión",
      });
    } finally {
      state.positionHistoryLoading.delete(symbol);
      refreshPositionCharts();
    }
  }

  function refreshPositionCharts() {
    if (!state.data) return;
    $$("[data-pos-chart]").forEach((el) => {
      const position = state.data.positions.find((p) => p.symbol === el.dataset.posChart);
      if (!position) return;
      el.innerHTML = positionChartHtml(position);
    });
  }

  async function closePosition(symbol) {
    if (!symbol || !state.data || state.closingPositions.has(symbol)) return;
    const position = state.data.positions.find((p) => p.symbol === symbol);
    if (!position) {
      showToast(`La posición ${symbol} ya no está abierta`);
      fetchData();
      return;
    }
    const isLive = state.data.config.mode === "live";
    const qtyText = `${fmtQty(position.quantity)} ${position.base_asset}`;
    const warning = isLive
      ? `Se enviará una orden de VENTA REAL a mercado en Bitvavo por ${qtyText}.`
      : `Se simulará una venta a mercado por ${qtyText}.`;
    if (!window.confirm(`¿Cerrar ${symbol} ahora?\n\n${warning}`)) return;
    state.closingPositions.add(symbol);
    renderActiveView();
    try {
      const response = await apiFetch("/api/positions/close", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ symbol }),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      const result = JSON.parse(text);
      if (Number(result.remaining_quantity) > 0) {
        showToast(`Venta parcial de ${symbol}: quedan ${fmtQty(result.remaining_quantity)} ${position.base_asset} · PnL neto ${fmtPnlSigned(result.net_pnl_quote)} (${fmtPct(result.net_pnl_pct, 2, true)})`);
      } else {
        showToast(`Posición ${symbol} cerrada · PnL neto ${fmtPnlSigned(result.net_pnl_quote)} (${fmtPct(result.net_pnl_pct, 2, true)})`);
      }
      fetchData();
      setTimeout(() => fetchData(), 800);
    } catch (error) {
      state.closingPositions.delete(symbol);
      const message = error instanceof Error && error.message ? error.message : "Error de conexión";
      showToast(`No se pudo cerrar ${symbol}: ${message}`);
      fetchData();
    } finally {
      renderActiveView();
    }
  }

  function renderPositionsView() {
    const data = state.data;
    const positions = data.positions;
    $("#positions-summary").textContent = `${positions.length} de ${data.config.max_open_positions} posiciones abiertas`;
    $("#positions-full").innerHTML = positions.length
      ? positions.map((p) => positionCard(p)).join("")
      : emptyState("Sin posiciones abiertas", "No hay compras simuladas en curso. La próxima propuesta aceptada por el filtro se ejecutará contra el libro de órdenes real de Bitvavo y aparecerá aquí.", "activity");
    ensurePositionHistories(positions);

    const wallet = data.wallet;
    const walletQuotes = wallet.quote_assets || [wallet.quote_asset];
    $("#wallet-updated").textContent = `Actualizada ${fmtDateTime(wallet.updated_at)}`;
    $("#wallet-body").innerHTML = wallet.balances.length
      ? wallet.balances.map((b) => {
          const isQuote = walletQuotes.includes(b.asset);
          return `<tr>
            <td><div class="pair"><span class="coin-badge">${esc(b.asset.slice(0, 4))}</span><div class="pair-name"><strong>${esc(b.asset)}</strong><small>${isQuote ? "Moneda de cotización" : "Activo en cartera"}</small></div></div></td>
            <td class="num mono">${isQuote ? fmtMoneyQuote(b.free, b.asset, 4) : `${fmtQty(b.free)} ${esc(b.asset)}`}</td>
            <td><span class="tag ${isQuote ? "accent" : "info"}">${isQuote ? "Liquidez" : "Posición"}</span></td>
          </tr>`;
        }).join("")
      : `<tr><td colspan="3">${emptyState("Wallet vacía", "No hay saldos simulados disponibles.", "wallet")}</td></tr>`;
  }

  // ---------- Mercado ----------
  function renderMarket() {
    const data = state.data;
    const scan = data.scan;
    const withAnalysis = data.markets.filter((m) => m.analysis).length;
    const scanCards = [
      { label: "Último escaneo", value: `<span data-scan-last>${esc(scanLastText())}</span>`, sub: scan.last_scan_at ? fmtDateTime(scan.last_scan_at) : "Esperando primer escaneo" },
      { label: "Próximo escaneo", value: `<span data-scan-next>${esc(scanNextText())}</span>`, sub: data.bot.paused ? "Bot en pausa: sin escaneos" : `Cada ${data.config.scan_interval_secs} s · cuenta atrás en vivo` },
      { label: "Tickers recibidos", value: esc(fmtNum(scan.tickers_received, 0, 0)), sub: `${data.bot.tracked_symbols} pares rastreados (${((data.config && data.config.quote_assets) || [data.bot.quote_asset]).join(", ")})` },
      { label: "Elegibles / candidatos", value: esc(`${scan.eligible} / ${scan.candidates}`), sub: "Tras volumen mínimo y ranking" },
      { label: "Universo analizado", value: esc(`${withAnalysis} / ${data.markets.length}`), sub: `Escaneos realizados: ${scan.scan_count}` },
    ];
    $("#scan-strip").innerHTML = scanCards.map(({ label, value, sub }) => `
      <div class="scan-card"><span class="scan-label">${esc(label)}</span><span class="scan-value">${value}</span><span class="scan-sub">${esc(sub)}</span></div>`).join("");

    const body = $("#market-body");
    if (!data.markets.length) {
      body.innerHTML = `<tr><td colspan="9">${emptyState("Esperando datos de mercado", "El scanner consultará los tickers de Bitvavo y el analizador calculará los indicadores. Los resultados aparecerán aquí en el próximo escaneo.", "activity")}</td></tr>`;
      return;
    }
    const rows = [];
    for (const row of data.markets) {
      const a = row.analysis;
      const [statusText, statusCls] = marketStatus(row);
      const score = a ? a.score : null;
      const scoreCls = score !== null && score < 50 ? "low" : "";
      const open = state.expandedMarkets.has(row.symbol);
      rows.push(`
        <tr class="expandable ${open ? "open" : ""} ${row.in_last_scan ? "" : "stale"}" data-symbol="${esc(row.symbol)}" tabindex="0" aria-expanded="${open}">
          <td>
            <div class="pair">
              <span class="coin-badge">${esc((row.base_asset || "?").slice(0, 4))}</span>
              <div class="pair-name"><strong>${esc(row.symbol)}</strong><small>${row.in_last_scan ? "En el último escaneo" : "Fuera del último escaneo"}</small></div>
            </div>
          </td>
          <td class="num mono">${fmtPrice(row.price)}</td>
          <td class="num ${pnlClass(row.change_24h_pct)}">${fmtPct(row.change_24h_pct, 2, true)}</td>
          <td class="num mono" title="${esc(fmtMoney(row.quote_volume_24h))}">${esc(fmtCompact(row.quote_volume_24h))}</td>
          <td class="num">${a ? `<span class="score-cell"><span class="score-num">${fmtNum(score, 1, 1)}</span><span class="score-track"><span class="score-fill ${scoreCls}" style="width:${Math.max(0, Math.min(100, score))}%"></span></span></span>` : '<span class="muted">—</span>'}</td>
          <td>${a ? trendBadge(a.trend) : '<span class="muted">—</span>'}</td>
          <td class="num mono">${a ? fmtNum(a.rsi, 1, 1) : "—"}</td>
          <td class="num mono">${a ? fmtPct(a.atr_pct, 2, false) : "—"}</td>
          <td>${statusTag(statusText, statusCls)}</td>
        </tr>`);
      if (open) {
        rows.push(`<tr class="detail-row"><td colspan="9">${marketDetail(row)}</td></tr>`);
      }
    }
    body.innerHTML = rows.join("");
  }

  function marketDetail(row) {
    const a = row.analysis;
    const kv = [];
    if (a) {
      kv.push(["Score", `${fmtNum(a.score, 1, 1)} / 100`]);
      kv.push(["Tendencia", a.trend === "bullish" ? "Alcista" : a.trend === "bearish" ? "Bajista" : "Neutral"]);
      kv.push(["EMA 9", fmtPrice(a.ema_fast)]);
      kv.push(["EMA 21", fmtPrice(a.ema_slow)]);
      kv.push(["EMA 50", fmtPrice(a.ema_trend)]);
      kv.push(["RSI 14", fmtNum(a.rsi, 1, 1)]);
      kv.push(["ATR 14", fmtPrice(a.atr)]);
      kv.push(["ATR %", fmtPct(a.atr_pct, 2, false)]);
      kv.push(["Volumen relativo", `x${fmtNum(a.volume_ratio, 2, 2)}`]);
      kv.push(["Momentum 10 velas", fmtPct(a.momentum_pct, 2, true)]);
      kv.push(["Velas usadas", String(a.candles_used)]);
      kv.push(["Analizado", fmtDateTime(a.ts)]);
    }
    kv.push(["Bid / Ask", `${fmtPrice(row.bid)} / ${fmtPrice(row.ask)}`]);
    kv.push(["Spread", fmtPct(row.spread_pct, 3, false)]);
    kv.push(["Máx. / Mín. 24 h", `${fmtPrice(row.high_24h)} / ${fmtPrice(row.low_24h)}`]);
    kv.push(["Volumen base 24 h", `${fmtQty(row.base_volume_24h)} ${row.base_asset}`]);
    kv.push(["Ranking scanner", fmtNum(row.rank_score, 3, 3)]);
    kv.push(["Candidato desde", row.candidate_at ? fmtDateTime(row.candidate_at) : "—"]);

    const reasons = [];
    if (a && a.reasons) {
      a.reasons.forEach((r) => reasons.push({ cls: "", text: r }));
    }
    if (row.analysis_rejected) {
      reasons.push({ cls: "warn", text: `Análisis descartado: ${row.analysis_rejected.reason}` });
    }
    if (row.filter) {
      const f = row.filter;
      if (f.status === "accepted" || f.status === "executed") {
        reasons.push({ cls: "", text: "Filtro aceptado: la operación cumple score, tendencia, volatilidad, volumen y riesgo." });
      } else if (f.status === "rejected") {
        f.reasons.forEach((r) => reasons.push({ cls: "warn", text: `Filtro: ${r}` }));
      } else if (f.status === "buy_rejected") {
        f.reasons.forEach((r) => reasons.push({ cls: "down", text: `Compra rechazada: ${r}` }));
      }
    }
    if (!reasons.length) {
      reasons.push({ cls: "", text: "Sin motivos registrados todavía para este símbolo." });
    }

    const filterKv = [];
    if (row.filter) {
      const f = row.filter;
      const statusLabel = {
        executed: "Ejecutada",
        accepted: "Aceptada",
        rejected: "Rechazada",
        buy_rejected: "Compra rechazada",
      }[f.status] || f.status;
      filterKv.push(["Estado filtro", statusLabel]);
      if (isNum(f.entry_price)) filterKv.push(["Entrada propuesta", fmtPrice(f.entry_price)]);
      if (isNum(f.stop_loss)) filterKv.push(["Stop loss", fmtPrice(f.stop_loss)]);
      if (isNum(f.take_profit)) filterKv.push(["Take profit", fmtPrice(f.take_profit)]);
      if (isNum(f.quantity)) filterKv.push(["Cantidad", fmtQty(f.quantity)]);
      if (isNum(f.notional_quote)) filterKv.push(["Nocional", fmtMoney(f.notional_quote)]);
      if (isNum(f.risk_quote)) filterKv.push(["Riesgo", fmtMoney(f.risk_quote)]);
      if (isNum(f.stop_loss_pct)) filterKv.push(["Distancia stop", fmtPct(f.stop_loss_pct, 2, false)]);
      if (isNum(f.take_profit_pct)) filterKv.push(["Distancia objetivo", fmtPct(f.take_profit_pct, 2, false)]);
      filterKv.push(["Decidido", fmtDateTime(f.ts)]);
    } else {
      filterKv.push(["Estado filtro", "Aún no evaluado"]);
    }

    return `
      <div class="detail-box">
        <div class="detail-section">
          <h4>Indicadores y mercado</h4>
          <div class="detail-kv">${kv.map(([k, v]) => `<div><span class="k">${esc(k)}</span><span class="v">${esc(v)}</span></div>`).join("")}</div>
        </div>
        <div class="detail-section">
          <h4>Decisión del pipeline</h4>
          <div class="detail-kv" style="margin-bottom:10px">${filterKv.map(([k, v]) => `<div><span class="k">${esc(k)}</span><span class="v">${esc(v)}</span></div>`).join("")}</div>
          <ul class="reason-list">${reasons.map((r) => `<li class="${r.cls}">${esc(r.text)}</li>`).join("")}</ul>
        </div>
      </div>`;
  }

  // ---------- Operaciones ----------
  function renderTrades() {
    const data = state.data;
    const perf = data.performance;
    const trades = data.trades || [];
    const stats = [
      ["PnL neto realizado", fmtPnlSigned(perf.realized_pnl_net), pnlClass(perf.realized_pnl_net), `${perf.wins} ganadoras · ${perf.losses} perdedoras`],
      ["Comisiones totales", fmtMoney(perf.total_fees_quote, 4), "", "Incluye entradas de posiciones abiertas"],
      ["Tasa de acierto", perf.total_trades > 0 ? `${fmtNum(perf.win_rate_pct, 1, 1)} %` : "—", "", `Expectativa ${fmtPnlSigned(perf.expectancy_quote, 2)}`],
      ["Profit factor", perf.profit_factor === null ? (perf.wins > 0 ? "∞" : "—") : fmtNum(perf.profit_factor, 2, 2), "", "Ganancias netas / pérdidas netas"],
    ];
    $("#trade-stats").innerHTML = stats.map(([label, value, cls, sub]) => `
      <div class="trade-stat"><span class="label">${esc(label)}</span><div class="value ${cls}">${esc(value)}</div><div class="sub">${esc(sub)}</div></div>`).join("");

    const body = $("#trades-body");
    if (!trades.length) {
      body.innerHTML = `<tr><td colspan="10">${emptyState("Todavía no hay operaciones cerradas", "Cuando el vigilante de ventas cierre una posición por stop loss, take profit o trailing stop, la operación aparecerá aquí con el desglose completo de comisiones y PnL neto.", "receipt")}</td></tr>`;
      return;
    }
    const rows = [];
    for (const t of trades) {
      const open = state.expandedTrades.has(t.id);
      const tq = tradeQuote(t);
      rows.push(`
        <tr class="expandable ${open ? "open" : ""}" data-trade="${esc(t.id)}" tabindex="0" aria-expanded="${open}">
          <td><div class="pair"><span class="coin-badge">${esc((t.base_asset || "?").slice(0, 4))}</span><div class="pair-name"><strong>${esc(t.symbol)}</strong><small>Score ${fmtNum(t.score, 1, 1)}</small></div></div></td>
          <td class="nowrap">${esc(fmtShortDate(t.closed_at))}</td>
          <td class="num mono">${fmtPrice(t.entry_price)}</td>
          <td class="num mono">${fmtPrice(t.exit_price)}</td>
          <td class="num mono">${fmtQty(t.quantity)}</td>
          <td class="num mono">${fmtMoneyQuote(t.fees_quote, tq, 4)}</td>
          <td class="num mono ${pnlClass(t.net_pnl_quote)}">${esc(fmtPnlSignedQuote(t.net_pnl_quote, tq, 4))}</td>
          <td class="num mono ${pnlClass(t.net_pnl_pct)}">${esc(fmtPct(t.net_pnl_pct, 2, true))}</td>
          <td>${exitReasonTag(t.exit_reason, Number(t.net_pnl_quote) > 0)}</td>
          <td class="num mono">${esc(fmtDuration(t.duration_secs))}</td>
        </tr>`);
      if (open) {
        rows.push(`
          <tr class="detail-row"><td colspan="10">
            <div class="detail-box">
              <div class="detail-section">
                <h4>Desglose económico</h4>
                <div class="detail-kv">
                  <div><span class="k">Invertido (con comisión)</span><span class="v">${fmtMoneyQuote(t.quote_invested, tq, 4)}</span></div>
                  <div><span class="k">Recibido neto</span><span class="v">${fmtMoneyQuote(t.quote_received, tq, 4)}</span></div>
                  <div><span class="k">PnL bruto</span><span class="v">${fmtPnlSignedQuote(t.gross_pnl_quote, tq, 4)} (${fmtPct(t.gross_pnl_pct, 2, true)})</span></div>
                  <div><span class="k">Comisión entrada</span><span class="v">${fmtMoneyQuote(t.entry_fee_quote, tq, 4)}</span></div>
                  <div><span class="k">Comisión salida</span><span class="v">${fmtMoneyQuote(t.exit_fee_quote, tq, 4)}</span></div>
                  <div><span class="k">Comisiones totales</span><span class="v">${fmtMoneyQuote(t.fees_quote, tq, 4)}</span></div>
                  <div><span class="k">PnL neto</span><span class="v ${pnlClass(t.net_pnl_quote)}">${fmtPnlSignedQuote(t.net_pnl_quote, tq, 4)} (${fmtPct(t.net_pnl_pct, 2, true)})</span></div>
                </div>
              </div>
              <div class="detail-section">
                <h4>Ejecución y trazabilidad</h4>
                <div class="detail-kv">
                  <div><span class="k">Apertura</span><span class="v">${fmtDateTime(t.opened_at)}</span></div>
                  <div><span class="k">Cierre</span><span class="v">${fmtDateTime(t.closed_at)}</span></div>
                  <div><span class="k">Duración</span><span class="v">${fmtDuration(t.duration_secs)}</span></div>
                  <div><span class="k">Deslizamiento entrada</span><span class="v">${fmtPct(t.entry_slippage_pct, 3, true)}</span></div>
                  <div><span class="k">Deslizamiento salida</span><span class="v">${fmtPct(t.exit_slippage_pct, 3, true)}</span></div>
                  <div><span class="k">Spread entrada</span><span class="v">${fmtPct(t.entry_spread_pct, 3, false)}</span></div>
                  <div><span class="k">Spread salida</span><span class="v">${fmtPct(t.exit_spread_pct, 3, false)}</span></div>
                  <div><span class="k">Score de entrada</span><span class="v">${fmtNum(t.score, 1, 1)}</span></div>
                  <div><span class="k">Orden entrada</span><span class="v mono">${esc(t.entry_order_id)}</span></div>
                  <div><span class="k">Orden salida</span><span class="v mono">${esc(t.exit_order_id)}</span></div>
                </div>
              </div>
            </div>
          </td></tr>`);
      }
    }
    body.innerHTML = rows.join("");
  }

  // ---------- API ----------
  const LATENCY_LIMIT_MS = 1000;
  const LATENCY_WARN_MS = 700;
  const RATE_WARN_PCT = 30;
  const RATE_DANGER_PCT = 10;

  function latencyLevel(ms) {
    if (!isNum(ms) || ms <= 0) return "ok";
    if (ms >= LATENCY_LIMIT_MS) return "over";
    if (ms >= LATENCY_WARN_MS) return "warn";
    return "ok";
  }
  function latencyClass(ms) {
    const level = latencyLevel(ms);
    return level === "over" ? "limit-over" : level === "warn" ? "limit-warn" : "";
  }
  function rateLimitState(remaining, limit, httpStatus) {
    if (httpStatus === 429) return { level: "over", pct: 0, label: "Límite alcanzado" };
    if (!isNum(remaining) || !isNum(limit) || limit <= 0) return null;
    const pct = Math.max(0, Math.min(100, (remaining / limit) * 100));
    if (remaining <= 0 || pct <= RATE_DANGER_PCT) {
      return { level: "over", pct, label: remaining <= 0 ? "Límite alcanzado" : "Muy cerca del límite" };
    }
    if (pct <= RATE_WARN_PCT) return { level: "warn", pct, label: "Cerca del límite" };
    return { level: "ok", pct, label: "Margen suficiente" };
  }
  function limitMeterHtml(pct, level, markers = [], ariaLabel = "") {
    const width = Math.max(0, Math.min(100, isNum(pct) ? pct : 0));
    const markerHtml = markers.map((marker) => `<span class="limit-meter-marker ${esc(marker.cls || "")}" style="left:${Math.max(0, Math.min(100, marker.at))}%" title="${esc(marker.title || "")}"></span>`).join("");
    return `<div class="limit-meter ${esc(level)}" role="img" aria-label="${esc(ariaLabel)}"><span class="limit-meter-fill" style="width:${width.toFixed(1)}%"></span>${markerHtml}</div>`;
  }
  function rateLimitCellHtml(remaining, limit, httpStatus) {
    const stateInfo = rateLimitState(remaining, limit, httpStatus);
    if (!isNum(remaining)) return "—";
    const text = `${fmtNum(remaining, 0, 0)}${isNum(limit) && limit > 0 ? ` / ${fmtNum(limit, 0, 0)}` : ""}`;
    if (!stateInfo) return text;
    const cls = stateInfo.level === "over" ? "limit-over" : stateInfo.level === "warn" ? "limit-warn" : "";
    const tag = stateInfo.level === "ok" ? "" : ` <span class="tag ${stateInfo.level === "over" ? "down" : "warn"}">${esc(stateInfo.label)}</span>`;
    return `<span class="${cls}" title="${esc(stateInfo.label)}">${text}</span>${tag}`;
  }

  function renderApi() {
    const api = state.data.api;
    const apiKey = JSON.stringify(api);
    if (apiKey === state.apiCacheKey) return;
    state.apiCacheKey = apiKey;
    const endpoints = api.endpoints || [];
    const totalCalls = api.total_calls || 0;
    let weightedSum = 0;
    let weightedCalls = 0;
    let maxP95 = 0;
    let maxP95Name = "—";
    for (const ep of endpoints) {
      weightedSum += ep.avg_ms * ep.calls;
      weightedCalls += ep.calls;
      if (ep.p95_ms > maxP95) { maxP95 = ep.p95_ms; maxP95Name = ep.endpoint; }
    }
    const weightedAvg = weightedCalls > 0 ? weightedSum / weightedCalls : 0;
    const latestLimit = (api.recent || []).find((r) => r.rate_limit_limit !== null && r.rate_limit_limit !== undefined);
    const limitState = latestLimit ? rateLimitState(latestLimit.rate_limit_remaining, latestLimit.rate_limit_limit, latestLimit.http_status) : null;
    const rateLimitValue = latestLimit ? `${fmtNum(latestLimit.rate_limit_remaining, 0, 0)} / ${fmtNum(latestLimit.rate_limit_limit, 0, 0)}` : "—";
    const rateLimitSub = latestLimit && latestLimit.rate_limit_limit
      ? `${fmtNum((latestLimit.rate_limit_remaining / latestLimit.rate_limit_limit) * 100, 1, 1)} % disponible · ${limitState ? limitState.label : "sin estado"} · límite ${fmtNum(latestLimit.rate_limit_limit, 0, 0)} · reinicio ${latestLimit.rate_limit_reset_at ? fmtTime(new Date(latestLimit.rate_limit_reset_at)) : "—"}`
      : "Sin cabeceras de límite todavía";
    const errorCls = api.total_errors > 0 ? "neg" : "";
    const avgLevel = latencyLevel(weightedAvg);
    const p95Level = latencyLevel(maxP95);
    const latencyMarkers = [
      { at: (LATENCY_WARN_MS / LATENCY_LIMIT_MS) * 100, cls: "warn", title: `Aviso: ${fmtNum(LATENCY_WARN_MS, 0, 0)} ms` },
      { at: 100, cls: "limit", title: `Límite: ${fmtNum(LATENCY_LIMIT_MS, 0, 0)} ms` },
    ];
    const rateMarkers = [
      { at: RATE_WARN_PCT, cls: "warn", title: `Aviso: queda ${RATE_WARN_PCT} %` },
      { at: RATE_DANGER_PCT, cls: "danger", title: `Crítico: queda ${RATE_DANGER_PCT} %` },
    ];
    const stats = [
      {
        label: "Llamadas totales",
        value: fmtNum(api.total_calls, 0, 0),
        icon: ICONS.server,
        iconCls: "",
        valueCls: errorCls,
        sub: `${fmtNum(api.total_errors, 0, 0)} errores · ${fmtPct(api.error_rate_pct, 2, false)}`,
        meter: "",
      },
      {
        label: "Latencia media",
        value: fmtMs(weightedAvg),
        icon: ICONS.activity,
        iconCls: avgLevel === "over" ? "red" : avgLevel === "warn" ? "amber" : "blue",
        valueCls: latencyClass(weightedAvg),
        sub: `Límite ${fmtNum(LATENCY_LIMIT_MS, 0, 0)} ms · aviso desde ${fmtNum(LATENCY_WARN_MS, 0, 0)} ms`,
        meter: limitMeterHtml((weightedAvg / LATENCY_LIMIT_MS) * 100, avgLevel, latencyMarkers, `Latencia media ${fmtMs(weightedAvg)}; límite ${fmtNum(LATENCY_LIMIT_MS, 0, 0)} ms`),
      },
      {
        label: "p95 más alto",
        value: fmtMs(maxP95),
        icon: ICONS.target,
        iconCls: p95Level === "over" ? "red" : p95Level === "warn" ? "amber" : "blue",
        valueCls: latencyClass(maxP95),
        sub: `${maxP95Name} · límite ${fmtNum(LATENCY_LIMIT_MS, 0, 0)} ms`,
        meter: limitMeterHtml((maxP95 / LATENCY_LIMIT_MS) * 100, p95Level, latencyMarkers, `p95 más alto ${fmtMs(maxP95)}; límite ${fmtNum(LATENCY_LIMIT_MS, 0, 0)} ms`),
      },
      {
        label: "Límite restante",
        value: rateLimitValue,
        icon: ICONS.shield,
        iconCls: limitState ? (limitState.level === "over" ? "red" : limitState.level === "warn" ? "amber" : "green") : "",
        valueCls: limitState ? (limitState.level === "over" ? "limit-over" : limitState.level === "warn" ? "limit-warn" : "") : "",
        sub: rateLimitSub,
        meter: limitState ? limitMeterHtml(limitState.pct, limitState.level, rateMarkers, `Límite restante ${rateLimitValue}; ${limitState.label}`) : "",
      },
    ];
    $("#api-stats").innerHTML = stats.map(({ label, value, icon, iconCls, valueCls, sub, meter }) => `
      <article class="card kpi-card">
        <div class="kpi-top"><span class="kpi-label">${esc(label)}</span><span class="kpi-icon ${iconCls}">${icon}</span></div>
        <div class="kpi-value ${valueCls}">${esc(value)}</div>
        ${meter}
        <div class="kpi-sub">${esc(sub)}</div>
      </article>`).join("");
    $("#api-since").textContent = `Métricas desde ${fmtDateTime(api.since)} · Límite de latencia ${fmtNum(LATENCY_LIMIT_MS, 0, 0)} ms (aviso ≥${fmtNum(LATENCY_WARN_MS, 0, 0)} ms)`;

    const epBody = $("#api-endpoints");
    epBody.innerHTML = endpoints.length
      ? endpoints.map((ep) => {
          const statusOk = ep.errors === 0;
          const statusText = ep.last_status === null || ep.last_status === undefined ? "—" : `HTTP ${ep.last_status}`;
          return `<tr>
            <td class="mono">${esc(ep.endpoint)}</td>
            <td class="num mono">${fmtNum(ep.calls, 0, 0)}</td>
            <td class="num mono ${ep.errors > 0 ? "neg" : ""}">${fmtNum(ep.errors, 0, 0)}${ep.errors > 0 ? ` <small class="muted">(${fmtPct(ep.error_rate_pct, 1, false)})</small>` : ""}</td>
            <td class="num mono ${latencyClass(ep.avg_ms)}">${fmtMs(ep.avg_ms)}</td>
            <td class="num mono ${latencyClass(ep.p50_ms)}">${fmtMs(ep.p50_ms)}</td>
            <td class="num mono ${latencyClass(ep.p95_ms)}">${fmtMs(ep.p95_ms)}</td>
            <td class="num mono ${latencyClass(ep.p99_ms)}">${fmtMs(ep.p99_ms)}</td>
            <td class="num mono ${latencyClass(ep.max_ms)}">${fmtMs(ep.max_ms)}</td>
            <td class="num mono ${latencyClass(ep.last_ms)}">${fmtMs(ep.last_ms)}</td>
            <td class="num mono">${fmtBytes(ep.avg_bytes)}</td>
            <td>${statusTag(`${statusText}${statusOk ? "" : " · error"}`, statusOk ? "up" : "down")}${ep.last_error ? ` <span class="muted" title="${esc(ep.last_error)}">ⓘ</span>` : ""}</td>
            <td class="num mono">${rateLimitCellHtml(ep.rate_limit_remaining, ep.rate_limit_limit, ep.last_status)}</td>
          </tr>`;
        }).join("")
      : `<tr><td colspan="12">${emptyState("Sin llamadas registradas", "Aún no se ha medido ninguna petición HTTP a Bitvavo.", "server")}</td></tr>`;

    const recent = api.recent || [];
    $("#api-recent-meta").textContent = `Últimas ${Math.min(recent.length, 30)} de ${fmtNum(recent.length, 0, 0)} llamadas guardadas en memoria`;
    const recentBody = $("#api-recent");
    recentBody.innerHTML = recent.length
      ? recent.slice(0, 30).map((r) => {
          const status = r.http_status === null || r.http_status === undefined ? "—" : String(r.http_status);
          return `<tr>
            <td class="mono nowrap">${esc(fmtTime(r.ts))}</td>
            <td class="mono">${esc(r.endpoint)}</td>
            <td>${r.resource ? esc(r.resource) : '<span class="muted">—</span>'}</td>
            <td class="num mono ${latencyClass(r.latency_ms)}">${fmtMs(r.latency_ms)}</td>
            <td class="mono">${esc(status)}</td>
            <td>${statusTag(r.ok ? "OK" : `Error${r.error ? `: ${shortText(r.error, 36)}` : ""}`, r.ok ? "up" : "down")}</td>
            <td class="num mono">${fmtBytes(r.bytes)}</td>
            <td class="num mono">${rateLimitCellHtml(r.rate_limit_remaining, r.rate_limit_limit, r.http_status)}</td>
          </tr>`;
        }).join("")
      : `<tr><td colspan="8">${emptyState("Sin llamadas recientes", "Las peticiones aparecerán aquí en cuanto el bot consulte la API.", "server")}</td></tr>`;
  }

  // ---------- Registro ----------
  function eventKey(ev) {
    return `${ev.ts}|${ev.agent}|${ev.kind}|${String(ev.summary || "").slice(0, 80)}`;
  }
  const EVENT_RANGE_MS = {
    "1h": 60 * 60 * 1000,
    "2h": 2 * 60 * 60 * 1000,
    "5h": 5 * 60 * 60 * 1000,
    "12h": 12 * 60 * 60 * 1000,
    "24h": 24 * 60 * 60 * 1000,
  };
  function filteredEvents() {
    const data = state.data;
    if (!data) return [];
    const search = state.eventsSearch.trim().toLowerCase();
    const rangeMs = EVENT_RANGE_MS[state.eventsRange];
    const cutoff = rangeMs ? Date.now() - rangeMs : null;
    return (data.events || []).filter((ev) => {
      if (state.eventsLevel !== "all" && ev.level !== state.eventsLevel) return false;
      if (state.eventsAgent !== "all" && ev.agent !== state.eventsAgent) return false;
      if (cutoff !== null) {
        const ts = Date.parse(ev.ts);
        if (!Number.isFinite(ts) || ts < cutoff) return false;
      }
      if (search) {
        const hay = `${ev.summary} ${ev.kind} ${ev.agent} ${JSON.stringify(ev.data || {})}`.toLowerCase();
        if (!hay.includes(search)) return false;
      }
      return true;
    });
  }
  function renderEvents() {
    const data = state.data;
    if (!data) return;
    const events = filteredEvents();
    const total = (data.events || []).length;
    const eventsKey = `${events.length}|${total}|${state.eventsLevel}|${state.eventsAgent}|${state.eventsRange}|${state.eventsSearch}|${JSON.stringify(events.slice(0, 300).map(eventKey))}`;
    if (eventsKey === state.eventsCacheKey) return;
    state.eventsCacheKey = eventsKey;
    const rangeLabel = state.eventsRange === "all" ? "" : ` · últimas ${state.eventsRange}`;
    $("#events-count").textContent = `${events.length} de ${total} eventos recientes coinciden con el filtro${rangeLabel}`;
    const list = $("#events-list");
    if (!events.length) {
      list.innerHTML = emptyState("Sin eventos que mostrar", total === 0 ? "El registro aparecerá cuando el bot emita sus primeros eventos." : "Prueba a cambiar el filtro de nivel, agente, tiempo o búsqueda.", "inbox");
      return;
    }
    list.innerHTML = events.slice(0, 300).map((ev) => {
      const key = eventKey(ev);
      const open = state.expandedEvents.has(key);
      return `<div class="event-item ${esc(ev.level)} ${open ? "open" : ""}" data-key="${esc(key)}">
        <div class="event-summary-row" role="button" tabindex="0" aria-expanded="${open}">
          <span class="event-time" title="${esc(fmtDateTime(ev.ts))}">${esc(fmtTime(ev.ts))}</span>
          <span class="level-tag ${esc(ev.level)}">${esc(String(ev.level).toUpperCase())}</span>
          <span class="event-agent">${esc(AGENT_LABELS[ev.agent] || ev.agent)}</span>
          <span class="event-summary">${esc(ev.summary)}</span>
        </div>
        <div class="event-details"><pre>${esc(JSON.stringify(ev.data, null, 2))}</pre></div>
      </div>`;
    }).join("");
  }

  // ---------- Configuración ----------
  const CONFIG_INTERVAL_OPTIONS = ["1m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d"];
  const CONFIG_GROUPS = [
    {
      title: "Estrategia, análisis y filtro",
      icon: "activity",
      intro: "Ritmo del pipeline, escaneo, análisis técnico y filtros de compra. Todos los campos son editables; pasa el ratón o enfoca el (?) para ver qué hace cada uno.",
      sections: [
        {
          title: "Ritmo y escaneo",
          fields: [
            ["scan_interval_secs", "Escaneo cada (s)", "Cada cuántos segundos el scanner busca oportunidades (SCAN_INTERVAL_SECS). Mínimo 60 s para no agotar el límite de la API de Bitvavo. En pausa no se ejecuta ningún escaneo."],
            ["sell_check_interval_secs", "Revisión de ventas cada (s)", "Cada cuántos segundos se revisan los precios de las posiciones abiertas para stop, objetivo, trailing y latido (SELL_CHECK_INTERVAL_SECS). Sigue activo con el bot en pausa."],
            ["heartbeat_interval_secs", "Latido cada (s)", "Cada cuántos segundos se registra un latido con el saldo libre de todas las cotizaciones y las posiciones (HEARTBEAT_INTERVAL_SECS)."],
            ["reconcile_interval_secs", "Reconciliación live cada (s)", "Cada cuántos segundos se comparan las posiciones locales con la cuenta real de Bitvavo (RECONCILE_INTERVAL_SECS)."],
            ["min_quote_volume", "Volumen mínimo 24 h ({quote})", "Volumen mínimo de 24 horas en la moneda cotizada para que un par entre en el ranking del scanner (MIN_QUOTE_VOLUME)."],
            ["max_candidates", "Candidatos por escaneo", "Número máximo de pares mejor rankeados que pasan al analizador técnico en cada escaneo (MAX_CANDIDATES)."],
          ],
        },
        {
          title: "Análisis",
          fields: [
            ["analysis_interval", "Temporalidad de análisis", "Temporalidad de las velas usadas para EMA, RSI, ATR y momentum (ANALYSIS_INTERVAL)."],
            ["analysis_candles", "Velas cerradas por análisis", "Cuántas velas cerradas usa el analizador (entre 60 y 999); la última vela descargada está en formación y se descarta (ANALYSIS_CANDLES)."],
          ],
        },
        {
          title: "Filtro de compra",
          fields: [
            ["min_score", "Score mínimo (0–100)", "Score técnico mínimo de 0 a 100 para aceptar una compra (MIN_SCORE)."],
            ["min_rsi", "RSI mínimo", "RSI 14 mínimo permitido; por debajo se rechaza por debilidad (MIN_RSI)."],
            ["max_rsi", "RSI máximo", "RSI 14 máximo permitido; por encima se rechaza por sobrecompra (MAX_RSI)."],
            ["min_volume_ratio", "Volumen relativo mínimo (×)", "Volumen de las últimas 5 velas frente a la media de las 20 anteriores; mínimo exigido (MIN_VOLUME_RATIO)."],
            ["min_atr_pct", "ATR mínimo (%)", "Volatilidad mínima (ATR %): por debajo el movimiento no compensa comisiones y spread (MIN_ATR_PCT)."],
            ["max_atr_pct", "ATR máximo (%)", "Volatilidad máxima (ATR %): por encima el stop sería demasiado arriesgado (MAX_ATR_PCT)."],
            ["max_spread_pct", "Spread máximo de entrada (%)", "Spread máximo del libro para comprar; también se revisa el libro real justo antes de enviar la orden (MAX_SPREAD_PCT)."],
            ["require_uptrend", "Exigir tendencia alcista", "Si está activo, solo compra con tendencia alcista; la tendencia bajista se bloquea siempre (REQUIRE_UPTREND)."],
            ["max_open_positions", "Máximo de posiciones abiertas", "Número máximo de posiciones abiertas a la vez (MAX_OPEN_POSITIONS)."],
            ["max_new_positions_per_scan", "Máximo de compras por escaneo", "Máximo de compras nuevas que el filtro propone en cada escaneo (MAX_NEW_POSITIONS_PER_SCAN)."],
          ],
        },
      ],
    },
    {
      title: "Riesgo y salidas",
      icon: "shield",
      intro: "Tamaño de cada compra, distancia de stops y gestión de la posición abierta.",
      sections: [
        {
          title: "Tamaño y riesgo",
          fields: [
            ["risk_per_trade_pct", "Riesgo por operación (%)", "Porcentaje del saldo libre que se arriesga por operación; el tope de posición y el stop pueden reducirlo (RISK_PER_TRADE_PCT)."],
            ["max_position_pct", "Tamaño máximo de posición (%)", "Porcentaje máximo del saldo que puede invertirse en una sola posición (MAX_POSITION_PCT)."],
            ["min_order_quote", "Orden mínima de compra ({quote})", "Nocional mínimo de compra en la moneda cotizada; solo bloquea compras, no ventas de cierre (MIN_ORDER_QUOTE)."],
            ["buy_buffer_pct", "Margen de compra (%)", "Margen extra de saldo reservado para comisión y deslizamiento en compras (BUY_BUFFER_PCT)."],
            ["max_slippage_pct", "Deslizamiento máximo de compra (%)", "Deslizamiento máximo de compra frente al punto medio real; si el libro lo supera, no se compra (MAX_SLIPPAGE_PCT)."],
          ],
        },
        {
          title: "Stop, objetivo y trailing",
          fields: [
            ["stop_atr_multiplier", "Multiplicador ATR del stop (×)", "Multiplicador de ATR para calcular la distancia inicial del stop (STOP_ATR_MULTIPLIER)."],
            ["min_stop_pct", "Distancia mínima al stop (%)", "Distancia mínima del stop respecto al precio de entrada (MIN_STOP_PCT)."],
            ["max_stop_pct", "Distancia máxima al stop (%)", "Distancia máxima del stop respecto al precio de entrada (MAX_STOP_PCT)."],
            ["risk_reward_ratio", "Ratio riesgo/beneficio (×)", "Veces que el take profit supera la distancia del stop; 2 significa objetivo del doble del riesgo (RISK_REWARD_RATIO)."],
            ["trailing_stop_pct", "Trailing stop (% · 0 = desactivado)", "Porcentaje que el trailing stop mantiene desde el máximo favorable; 0 lo desactiva (TRAILING_STOP_PCT)."],
            ["breakeven_at_r", "Punto de equilibrio (R)", "Beneficio en múltiplos del riesgo inicial (R) a partir del cual se activa el trailing y se protege la entrada (BREAKEVEN_AT_R)."],
          ],
        },
        {
          title: "Límites y pausas automáticas",
          fields: [
            ["cooldown_after_stop_minutes", "Enfriamiento tras stop loss (min · 0 = desactivado)", "Tras cerrar una posición por stop loss, el símbolo no se vuelve a comprar durante estos minutos (COOLDOWN_AFTER_STOP_MINUTES)."],
            ["max_daily_loss_pct", "Pérdida diaria máxima (% · 0 = desactivado)", "Si el capital operativo cae desde el inicio del día más que este porcentaje, el bot se pausa automáticamente (MAX_DAILY_LOSS_PCT)."],
            ["max_drawdown_pct", "Drawdown máximo (% · 0 = desactivado)", "Si la caída desde el pico del capital operativo supera este porcentaje, el bot se pausa automáticamente (MAX_DRAWDOWN_PCT)."],
          ],
        },
      ],
    },
  ];

  function kvRows(rows) {
    return rows.map(([k, v, isCode]) => `<div class="kv-row"><span class="k">${esc(k)}</span><span class="v">${isCode ? `<code>${esc(v)}</code>` : esc(v)}</span></div>`).join("");
  }

  function configFieldHtml(c, key, label, help) {
    const hasDraft = state.configDraft && Object.prototype.hasOwnProperty.call(state.configDraft, key);
    const raw = hasDraft ? state.configDraft[key] : c[key];
    const id = `config-field-${key}`;
    const displayLabel = String(label).replaceAll("{quote}", quoteAsset());
    const labelHtml = `<span class="config-label">${esc(displayLabel)} ${tooltipHtml(help)}</span>`;
    const dataAttrs = `data-config-field="${esc(key)}" data-config-label="${esc(displayLabel)}"`;
    if (key === "analysis_interval") {
      const selected = String(raw ?? "");
      const options = CONFIG_INTERVAL_OPTIONS.includes(selected) ? CONFIG_INTERVAL_OPTIONS : [selected, ...CONFIG_INTERVAL_OPTIONS];
      return `<label class="config-field" for="${id}">${labelHtml}<select id="${id}" ${dataAttrs} data-config-kind="select">${options.map((opt) => `<option value="${esc(opt)}" ${opt === selected ? "selected" : ""}>${esc(opt)}</option>`).join("")}</select></label>`;
    }
    if (Array.isArray(c[key])) {
      const text = Array.isArray(raw) ? raw.join(", ") : String(raw ?? "");
      return `<label class="config-field config-field-wide" for="${id}">${labelHtml}<input id="${id}" type="text" ${dataAttrs} data-config-kind="list" value="${esc(text)}" placeholder="Vacío = ninguno" autocomplete="off" spellcheck="false"></label>`;
    }
    if (typeof c[key] === "boolean") {
      return `<label class="config-field config-field-check" for="${id}"><input id="${id}" type="checkbox" ${dataAttrs} data-config-kind="bool" ${raw ? "checked" : ""}><span class="config-label">${esc(displayLabel)} ${tooltipHtml(help)}</span></label>`;
    }
    return `<label class="config-field" for="${id}">${labelHtml}<input id="${id}" type="number" inputmode="decimal" step="any" ${dataAttrs} data-config-kind="number" value="${esc(String(raw ?? ""))}" autocomplete="off"></label>`;
  }

  function configCardHtml(c, group) {
    const sections = group.sections.map((section) => `
      <div class="config-section-title">${esc(section.title)}</div>
      <div class="config-fields">${section.fields.map(([key, label, help]) => configFieldHtml(c, key, label, help)).join("")}</div>`).join("");
    return `<article class="card config-card config-edit-card">
      <h3>${ICONS[group.icon]} ${esc(group.title)}</h3>
      <p class="config-edit-intro">${esc(group.intro)}</p>
      ${sections}
    </article>`;
  }

  function configFieldEls() {
    const scope = $("#view-config");
    return scope ? $$("[data-config-field]", scope) : [];
  }

  function updateConfigBar() {
    const scope = $("#view-config");
    if (!scope) return;
    const busy = state.configSaving;
    const dirty = state.configDirty;
    $$("[data-config-status]", scope).forEach((status) => {
      status.textContent = busy ? "Guardando…" : (state.configError || (dirty ? "Cambios sin guardar" : "Sin cambios pendientes"));
      status.classList.toggle("error", !busy && Boolean(state.configError));
      status.classList.toggle("dirty", !busy && !state.configError && dirty);
    });
    $$("[data-config-save]", scope).forEach((btn) => { btn.disabled = busy || !dirty; });
    $$("[data-config-discard]", scope).forEach((btn) => { btn.disabled = busy || !dirty; });
    $$("[data-config-preset]", scope).forEach((btn) => { btn.disabled = busy; });
  }

  function configPayloadFromForm() {
    const fields = configFieldEls();
    if (!fields.length) return { error: "No se encontró el formulario de configuración." };
    const values = {};
    for (const el of fields) {
      const key = el.dataset.configField;
      const kind = el.dataset.configKind;
      const label = el.dataset.configLabel || key;
      if (kind === "bool") values[key] = el.checked;
      else if (kind === "list") {
        values[key] = el.value.split(",").map((part) => part.trim().toUpperCase()).filter(Boolean).sort();
      } else if (kind === "number") {
        const raw = el.value.trim();
        if (raw === "") return { error: `Falta un valor en «${label}».` };
        const num = Number(raw);
        if (!Number.isFinite(num)) return { error: `Valor no válido en «${label}».` };
        values[key] = num;
      } else {
        values[key] = el.value;
      }
    }
    return { values };
  }

  function configPayloadFromConfig(c) {
    const values = {};
    for (const el of configFieldEls()) {
      const key = el.dataset.configField;
      const value = c[key];
      values[key] = Array.isArray(value) ? [...value].sort() : value;
    }
    return values;
  }

  function syncConfigDraftFromForm() {
    if (!state.data) return;
    const draft = {};
    for (const el of configFieldEls()) {
      draft[el.dataset.configField] = el.type === "checkbox" ? el.checked : el.value;
    }
    state.configDraft = draft;
    const parsed = configPayloadFromForm();
    state.configDirty = parsed.error ? true : JSON.stringify(parsed.values) !== JSON.stringify(configPayloadFromConfig(state.data.config));
    state.configError = "";
    updateConfigBar();
  }

  async function applyConfigRequest(payload, successMessage) {
    if (state.configSaving) return;
    state.configSaving = true;
    state.configError = "";
    updateConfigBar();
    try {
      const response = await apiFetch("/api/config", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      const updated = JSON.parse(text);
      state.data.config = updated;
      if (state.data.bot) state.data.bot.max_open_positions = updated.max_open_positions;
      state.configDraft = null;
      state.configDirty = false;
      state.configSaving = false;
      state.configError = "";
      renderChrome();
      renderConfig(true);
      showToast(successMessage);
      fetchData();
    } catch (error) {
      state.configSaving = false;
      state.configError = error instanceof Error && error.message ? error.message : "No se pudo guardar la configuración.";
      updateConfigBar();
      showToast(state.configError);
    }
  }
  function updateMarketsBar() {
    const status = $("#markets-status");
    if (!status) return;
    const busy = state.marketsSaving;
    const dirty = state.marketsDirty;
    status.textContent = busy ? "Guardando…" : (state.marketsError || (dirty ? "Cambios sin guardar" : "Sin cambios pendientes"));
    status.classList.toggle("error", !busy && Boolean(state.marketsError));
    status.classList.toggle("dirty", !busy && !state.marketsError && dirty);
    const saveBtn = $("#markets-save");
    if (saveBtn) saveBtn.disabled = busy || !dirty;
    const discardBtn = $("#markets-discard");
    if (discardBtn) discardBtn.disabled = busy || !dirty;
    const resetBtn = $("#markets-reset");
    if (resetBtn) resetBtn.disabled = busy;
  }

  function renderMarketsEditor(force = false) {
    const container = $("#markets-editor");
    if (!container) return;
    const m = state.markets;
    if (!m) {
      if (!container.innerHTML) {
        container.innerHTML = `<article class="card config-card"><h3>Mercados por exchange</h3><p class="muted">Cargando mercados del exchange…</p></article>`;
      }
      return;
    }
    if (!force && (state.marketsDirty || container.contains(document.activeElement) || container.matches(":hover"))) {
      updateMarketsBar();
      return;
    }
    const quotes = Array.isArray(m.quotes) ? m.quotes : [];
    const groupsHtml = quotes.map((g) => {
      const selected = new Set((g.bases || []).map((b) => String(b).toUpperCase()));
      const all = !!g.all;
      const available = g.available || [];
      const checks = available.map((base) => {
        const checked = all || selected.has(base);
        return `<label class="market-check"><input type="checkbox" data-market-base="${esc(base)}" ${checked ? "checked" : ""} ${all ? "disabled" : ""}><span>${esc(base)}</span></label>`;
      }).join("");
      const count = all ? available.length : selected.size;
      return `<div class="market-group" data-market-group="${esc(g.quote)}">
        <div class="market-group-head">
          <div>
            <strong>${esc(g.quote)}</strong>
            <span class="muted" data-market-count>${count} de ${available.length} monedas</span>
          </div>
          <div class="market-group-actions">
            <label class="market-check market-check-all"><input type="checkbox" data-market-all ${all ? "checked" : ""}><span>Todas las de ${esc(g.quote)}</span></label>
            <button type="button" class="btn ghost btn-small" data-market-select-all="${esc(g.quote)}">Todas</button>
            <button type="button" class="btn ghost btn-small" data-market-select-none="${esc(g.quote)}">Ninguna</button>
          </div>
        </div>
        <div class="market-checks">${checks}</div>
      </div>`;
    }).join("");
    container.innerHTML = `<article class="card config-card config-wide markets-card">
      <div class="card-head">
        <div>
          <div class="eyebrow">Mercados por exchange</div>
          <h2>Monedas y cotizaciones de ${esc(m.exchange || "Bitvavo")}</h2>
          <p class="card-sub">Elige con checks qué monedas operar en cada cotización. Marca <strong>Todas</strong> para operar con todas las de esa cotización, o desmarca y elige solo unas cuantas. La moneda de valoración de las métricas es <strong>${esc(m.valuation_quote || quoteAsset())}</strong>.</p>
        </div>
        <span class="tag accent">${quotes.length} cotizaciones</span>
      </div>
      <div class="markets-groups">${groupsHtml || '<p class="muted">El exchange no devolvió mercados.</p>'}</div>
      <div class="config-save-bar">
        <span id="markets-status" class="config-status" role="status" aria-live="polite"></span>
        <div class="config-save-actions">
          <button type="button" class="btn ghost" id="markets-reset" title="Marca solo las monedas de la selección inicial de fábrica." ${state.marketsSaving ? "disabled" : ""}>Restaurar por defecto</button>
          <button type="button" class="btn ghost" id="markets-discard" ${state.marketsSaving || !state.marketsDirty ? "disabled" : ""}>Descartar</button>
          <button type="button" class="btn primary" id="markets-save" ${state.marketsSaving || !state.marketsDirty ? "disabled" : ""}>Guardar mercados</button>
        </div>
      </div>
      <p class="muted markets-note">Los cambios se aplican en caliente al siguiente escaneo. En modo papel, una cotización nueva recibe automáticamente su saldo simulado al guardar los mercados.</p>
    </article>`;
    updateMarketsBar();
  }

  async function fetchMarkets(force = false) {
    if (state.marketsFetching) return;
    if (!force && state.marketsDirty) return;
    state.marketsFetching = true;
    try {
      const response = await apiFetch("/api/markets", { cache: "no-store" });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data = await response.json();
      state.markets = data;
      state.marketsError = "";
      if (state.view === "config") renderMarketsEditor(force);
    } catch (error) {
      console.error("No se pudo consultar /api/markets:", error);
      state.marketsError = error instanceof Error && error.message ? error.message : "No se pudieron cargar los mercados.";
      if (state.view === "config") renderMarketsEditor(true);
    } finally {
      state.marketsFetching = false;
    }
  }

  function marketsPayloadFromForm() {
    const container = $("#markets-editor");
    const quotes = {};
    if (!container) return { error: "No se encontró el editor de mercados." };
    for (const group of $$("[data-market-group]", container)) {
      const quote = group.dataset.marketGroup;
      const master = $("[data-market-all]", group);
      const bases = $$("[data-market-base]:checked", group).map((el) => el.dataset.marketBase);
      if (master && master.checked) quotes[quote] = { all: true, bases: [] };
      else if (bases.length) quotes[quote] = { all: false, bases };
    }
    if (!Object.keys(quotes).length) return { error: "Selecciona al menos un mercado para operar." };
    return { quotes };
  }

  function updateMarketGroupCount(group) {
    const label = $("[data-market-count]", group);
    if (!label) return;
    const boxes = $$("[data-market-base]", group);
    const master = $("[data-market-all]", group);
    const checked = master && master.checked ? boxes.length : boxes.filter((box) => box.checked).length;
    label.textContent = `${checked} de ${boxes.length} monedas`;
  }

  function resetMarketsToDefaults() {
    const container = $("#markets-editor");
    const m = state.markets;
    if (!container || !m) return;
    const defaults = (m.defaults && m.defaults.quotes) || {};
    for (const group of $$("[data-market-group]", container)) {
      const quote = group.dataset.marketGroup;
      const def = defaults[quote] || { all: false, bases: [] };
      const all = !!def.all;
      const bases = new Set((def.bases || []).map((base) => String(base).toUpperCase()));
      const master = $("[data-market-all]", group);
      if (master) master.checked = all;
      $$("[data-market-base]", group).forEach((box) => {
        const checked = all || bases.has(String(box.dataset.marketBase).toUpperCase());
        box.checked = checked;
        box.disabled = all;
      });
      updateMarketGroupCount(group);
    }
    state.marketsDirty = true;
    state.marketsError = "";
    updateMarketsBar();
    showToast("Monedas por defecto marcadas. Pulsa Guardar mercados para aplicarlas.");
  }

  async function saveMarkets() {
    if (state.marketsSaving) return;
    const payload = marketsPayloadFromForm();
    if (payload.error) {
      state.marketsError = payload.error;
      updateMarketsBar();
      showToast(payload.error);
      return;
    }
    state.marketsSaving = true;
    state.marketsError = "";
    updateMarketsBar();
    try {
      const response = await apiFetch("/api/markets", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      state.markets = JSON.parse(text);
      state.marketsSaving = false;
      state.marketsDirty = false;
      state.marketsError = "";
      renderMarketsEditor(true);
      showToast("Mercados guardados");
      fetchData();
    } catch (error) {
      state.marketsSaving = false;
      state.marketsError = error instanceof Error && error.message ? error.message : "No se pudieron guardar los mercados.";
      updateMarketsBar();
      showToast(state.marketsError);
    }
  }

  function renderSystemConfig() {
    const data = state.data;
    if (!data) return;
    const container = $("#system-config");
    if (!container) return;
    const c = data.config;
    const s = data.session;
    const isLive = c.mode === "live";
    const exchangeName = c.exchange_name || "Bitvavo";
    const ruleRows = data.rules || [];
    const rulesHtml = ruleRows.length
      ? `<div class="table-scroll"><table class="data-table">
          <thead><tr><th>Mercado</th><th>Base</th><th>Estado</th><th class="num">Tick size</th><th class="num">Step size</th><th class="num">Mín. cantidad</th><th class="num">Máx. cantidad</th><th class="num">Mín. nocional</th><th class="num">Máx. nocional</th></tr></thead>
          <tbody>${ruleRows.map((r) => `<tr>
            <td><strong>${esc(r.symbol)}</strong></td>
            <td>${esc(r.base_asset)}</td>
            <td>${statusTag(r.status, r.status.toUpperCase() === "TRADING" ? "up" : "warn")}</td>
            <td class="num mono">${esc(r.tick_size)}</td>
            <td class="num mono">${esc(r.step_size)}</td>
            <td class="num mono">${fmtQty(r.min_qty)}</td>
            <td class="num mono">${fmtQty(r.max_qty)}</td>
            <td class="num mono">${esc(fmtMoneyQuote(r.min_notional, r.quote_asset))}</td>
            <td class="num mono">${r.max_notional === null || r.max_notional === undefined ? "—" : esc(fmtMoneyQuote(r.max_notional, r.quote_asset))}</td>
          </tr>`).join("")}</tbody>
        </table></div>`
      : `<p class="muted">No se cargaron reglas de mercado.</p>`;
    container.innerHTML = `
      <article class="card config-card config-note-card">
        <h3>${ICONS.shield} Mercados, cotizaciones y pausa</h3>
        <p><strong>Mercados por exchange:</strong> usa la pestaña <strong>Mercados</strong> para elegir con checks qué monedas operar en cada cotización (EUR, USDC y las que permita ${esc(exchangeName)}). Puedes marcar <strong>Todas</strong>, <strong>Ninguna</strong>, solo unas cuantas o pulsar <strong>Restaurar por defecto</strong>. La selección se guarda por exchange en <code>${esc(s.state_dir)}/${esc(c.mode)}/exchanges/${esc(c.exchange || "bitvavo")}.json</code> y se aplica en caliente al siguiente escaneo.</p>
        <p><strong>Cotizaciones activas:</strong> ${esc((c.quote_assets || [c.quote_asset]).join(", "))} · moneda de valoración de las métricas: <strong>${esc(c.quote_asset)}</strong>. Cada posición y operación conserva su propia cotización; el panel convierte el capital y el PnL agregados a la moneda de valoración con el par de cambio del exchange.</p>
        <p><strong>Pausa:</strong> el botón Pausar de la barra superior detiene escaneos y compras nuevas sin matar el proceso; las posiciones abiertas siguen vigiladas y pueden cerrarse por stop, objetivo o trailing. Reanudar fuerza un escaneo inmediato.</p>
      </article>
      <div class="config-grid">
        <article class="card config-card">
          <h3>${ICONS.server} Conexión y sesión</h3>
          <div class="kv-list">
            ${kvRows([
              ["Exchange activo", `${c.exchange_name || c.exchange} (${c.exchange || "bitvavo"})`],
              ["Exchange guardado para reiniciar", `${c.saved_exchange || c.exchange} · ${c.saved_exchange === c.exchange ? "coincide con el activo" : "se aplicará al reiniciar"}`],
              ["Modo activo", isLive ? `${c.mode} · dinero real` : `${c.mode} · dinero simulado`],
              ["Modo guardado para reiniciar", `${c.saved_mode} · ${c.saved_mode === c.mode ? "coincide con el activo" : "se aplicará al reiniciar"}`],
              ["Cotizaciones activas", (c.quote_assets || [c.quote_asset]).join(", ")],
              ["Moneda de valoración", `${c.quote_asset} · métricas agregadas convertidas con el par del exchange`],
              ["URL base", c.base_url, true],
              ["Comisión por lado", isLive ? `${fmtPct(c.fee_pct, 2, false)} estimada · real según fills` : fmtPct(c.fee_pct, 2, false)],
              ["Saldo inicial por cotización", isLive ? `Saldo real de ${exchangeName}` : `Simulado · ${fmtMoney(c.starting_quote)}`],
              ["Dashboard", s.dashboard_url, true],
              ["Sesión", s.id],
              ["Carpeta de estado", s.state_dir, true],
              ["Carpeta de logs", s.log_dir, true],
              ["Informes de sesión", s.report_dir, true],
              ["Inicio de sesión", fmtDateTime(s.started_at)],
            ])}
          </div>
        </article>
        <article class="card config-card">
          <h3>${ICONS.wallet} ${isLive ? "Ejecución live" : "Ejecución simulada"} y archivos</h3>
          <div class="kv-list">
            ${kvRows([
              ["Tipo de orden", isLive ? `MARKET real en ${exchangeName} con operatorId y clientOrderId UUID` : `Mercado simulada contra libro real de ${exchangeName}`],
              ["Precio de ejecución", isLive ? "VWAP según los fills reales; reconciliación y cancelación si queda abierta" : "VWAP recorriendo bids/asks reales"],
              ["Comisión", isLive ? `${fmtPct(c.fee_pct, 2, false)} estimada para márgenes y PnL abierto; las reales salen de los fills` : `${fmtPct(c.fee_pct, 2, false)} sobre el nocional, por lado`],
              ["Spread de entrada", "Medido en el libro real; la compra se rechaza si supera MAX_SPREAD_PCT"],
              ["Deslizamiento", "Medido frente al punto medio; la compra se rechaza si supera MAX_SLIPPAGE_PCT"],
              ["Precisión de cantidad", `stepSize de ${exchangeName}`],
              ["Precisión de precio", `tickSize de ${exchangeName}`],
              ["Mínimos", "Mínimos reales de cantidad y nocional del exchange"],
              ["Estado de wallet", isLive ? `Cuenta real de ${exchangeName}` : `${s.state_dir}/paper/paper_wallet.json`, !isLive],
              ["Posiciones abiertas", `${s.state_dir}/${c.mode}/positions.json`, true],
              ["Histórico y curva", `${s.state_dir}/${c.mode}/analytics.json`, true],
              ["Configuración editable", `${s.state_dir}/${c.mode}/config.json`, true],
              ["Configuración de papel", `${s.state_dir}/paper/paper_settings.json`, true],
              ["Mercados por exchange", `${s.state_dir}/${c.mode}/exchanges/${c.exchange || "bitvavo"}.json`, true],
              ["Uso real guardado", `${s.state_dir}/execution.json`, true],
              ["Métricas API", `${s.report_dir}/api_metrics.json + session-*.json`, true],
              ["Logs completos", `${s.log_dir}/trading-YYYY-MM-DD.jsonl`, true],
            ])}
          </div>
        </article>
      </div>
      <article class="card table-card config-wide">
        <div class="card-head">
          <div>
            <div class="eyebrow">Reglas del exchange</div>
            <h2>Mercados y precisión de ${esc(exchangeName)}</h2>
            <p class="card-sub">Datos cargados en vivo desde la API pública de ${esc(exchangeName)}. El filtro redondea cantidades y niveles con estas reglas antes de operar.</p>
          </div>
          <span class="tag accent">${ruleRows.length} mercados</span>
        </div>
        ${rulesHtml}
      </article>`;
  }

  function renderConfig(force = false) {
    const data = state.data;
    if (!data) return;
    const content = $("#config-content");
    const riskContent = $("#config-risk-content");
    if (!content || !riskContent) return;
    const c = data.config;
    const s = data.session;
    const isLive = c.mode === "live";
    const busy = state.configSaving;
    const dirty = state.configDirty;
    const active = document.activeElement;
    const editing = content.contains(active) || riskContent.contains(active) || content.matches(":hover") || riskContent.matches(":hover");
    if (!force && (dirty || editing)) {
      updateConfigBar();
      return;
    }
    const exchangeName = c.exchange_name || "Bitvavo";
    const saveBar = (statusId) => `
      <div class="config-save-bar">
        <span id="${statusId}" class="config-status" role="status" aria-live="polite" data-config-status></span>
        <div class="config-save-actions">
          <button type="button" class="btn ghost" data-config-discard ${busy || !dirty ? "disabled" : ""}>Descartar</button>
          <button type="button" class="btn primary" data-config-save ${busy || !dirty ? "disabled" : ""}>Guardar cambios</button>
        </div>
      </div>`;
    content.innerHTML = `
      <div class="safety-note ${isLive ? "live-note" : ""}">
        ${ICONS.shield}
        <div>${isLive
          ? `<strong>Modo live activo: dinero real.</strong> Las órdenes se envían a ${esc(exchangeName)} con tu saldo real. Las comisiones reales salen de los fills; la comisión configurada es solo una estimación para márgenes y PnL abierto. Revisa riesgo, tamaño de posición y límites antes de operar.`
          : `<strong>Modo papel activo.</strong> Los precios y el libro son reales del exchange elegido, pero la wallet, las comisiones y las órdenes son simuladas. En la pestaña <strong>Paper</strong> puedes fijar el dinero en cartera, la comisión y reiniciar o limpiar el bot. El cambio a live se prepara en la pestaña <strong>Uso real (live)</strong> y no se aplica hasta reiniciar.`}</div>
      </div>
      <article class="card config-card config-presets">
        <div>
          <h3>${ICONS.target} Perfiles de configuración</h3>
          <p>Aplica un perfil completo de estrategia, análisis, filtro y riesgo. Después puedes ajustar cualquier campo a mano y guardar. Los cambios se aplican en caliente y se guardan en <code>${esc(s.state_dir)}/${esc(c.mode)}/config.json</code>.</p>
        </div>
        <div class="config-presets-actions">
          <button type="button" class="btn" data-config-preset="low_risk" ${busy ? "disabled" : ""}>Mínimo riesgo</button>
          <button type="button" class="btn" data-config-preset="default" ${busy ? "disabled" : ""}>Por defecto</button>
          <button type="button" class="btn" data-config-preset="high_risk" ${busy ? "disabled" : ""}>Alto riesgo</button>
        </div>
      </article>
      ${saveBar("config-status")}
      <div class="config-grid config-edit-grid">
        ${configCardHtml(c, CONFIG_GROUPS[0])}
      </div>
      <p class="muted config-tab-hint">Los campos de riesgo, salidas y pausas automáticas están en la pestaña <strong>Riesgo y salidas</strong>.</p>`;
    riskContent.innerHTML = `
      ${saveBar("config-risk-status")}
      <div class="config-grid config-edit-grid">
        ${configCardHtml(c, CONFIG_GROUPS[1])}
      </div>
      <p class="muted config-tab-hint">Los perfiles completos y los campos de entrada están en la pestaña <strong>Estrategia y filtro</strong>.</p>`;
    renderSystemConfig();
    updateConfigBar();
  }

  // ---------- Pestañas de configuración, papel y exchanges ----------
  const CONFIG_TABS = ["strategy", "risk", "paper", "markets", "exchanges", "system", "live"];
  function setConfigTab(tab) {
    if (!CONFIG_TABS.includes(tab)) return;
    state.configTab = tab;
    $$(".config-tab").forEach((btn) => {
      const on = btn.dataset.configTab === tab;
      btn.classList.toggle("active", on);
      btn.setAttribute("aria-selected", on ? "true" : "false");
    });
    $$(".config-panel").forEach((panel) => {
      const on = panel.dataset.configPanel === tab;
      panel.classList.toggle("active", on);
      panel.hidden = !on;
    });
    if (tab === "paper") { renderPaperSettings(true); fetchPaper(true); }
    if (tab === "exchanges") { renderExchangesManager(true); fetchExchanges(true); }
    if (tab === "markets") fetchMarkets(true);
  }

  function renderPaperSettings(force = false) {
    const container = $("#paper-config");
    if (!container || !state.data) return;
    const p = state.paper;
    if (!p) {
      if (!container.innerHTML) {
        container.innerHTML = `<article class="card config-card"><h3>Configuración de papel</h3><p class="muted">${state.paperError ? esc(state.paperError) : "Cargando cartera simulada…"}</p></article>`;
      }
      return;
    }
    if (!force && container.contains(document.activeElement)) return;
    const quote = p.valuation_quote || quoteAsset();
    const activeQuotes = (() => {
      const list = Array.isArray(p.quote_assets) && p.quote_assets.length
        ? p.quote_assets
        : ((state.data.config && state.data.config.quote_assets) || [quote]);
      const out = [];
      for (const item of [...list, quote]) {
        const upper = String(item || "").toUpperCase();
        if (upper && !out.includes(upper)) out.push(upper);
      }
      return out;
    })();
    const startingQuotes = p.starting_quotes && typeof p.starting_quotes === "object" ? p.starting_quotes : {};
    const startingFor = (q) => {
      const value = Number(startingQuotes[q]);
      return Number.isFinite(value) ? value : (Number(p.starting_quote) || 0);
    };
    const paperBalances = p.balances && typeof p.balances === "object" ? p.balances : {};
    const balanceEntries = [...new Set([...activeQuotes, ...Object.keys(paperBalances).map((key) => key.toUpperCase())])]
      .map((q) => ({ q, value: Number(paperBalances[q]) }))
      .filter((row) => Number.isFinite(row.value));
    const balanceText = balanceEntries.length
      ? balanceEntries.map((row) => `${fmtNum(row.value, 2, 2)} ${row.q}`).join(" · ")
      : "—";
    const configuredText = activeQuotes.map((q) => `${fmtNum(startingFor(q), 2, 2)} ${q}`).join(" · ");
    const busy = state.paperBusy;
    const hasHistory = Number(p.open_positions) > 0 || Number(p.total_trades) > 0;
    const status = busy ? "Procesando…" : (state.paperError || "Sin cambios pendientes");
    if (!p.available) {
      container.innerHTML = `
        <article class="card config-card paper-card">
          <div class="card-head">
            <div>
              <div class="eyebrow">Modo papel</div>
              <h2>Configuración de la cartera simulada</h2>
            </div>
            <span class="tag neutral">No disponible en ${esc(p.mode || "live")}</span>
          </div>
          <div class="live-banner">La configuración y el reinicio de la cartera de papel solo están disponibles cuando el bot arranca en modo papel. Para usarla, guarda el modo papel en la pestaña <strong>Uso real (live)</strong> y reinicia el bot.</div>
        </article>`;
      return;
    }
    container.innerHTML = `
      <article class="card config-card paper-card">
        <div class="card-head">
          <div>
            <div class="eyebrow">Modo papel</div>
            <h2>Configuración de la cartera simulada</h2>
            <p class="card-sub">Cambia el dinero simulado y la comisión para ver cómo se comporta la estrategia con distintos valores. Los precios, velas y libro de órdenes siguen siendo reales.</p>
          </div>
          <span class="tag up">Paper activo · sin dinero real</span>
        </div>
        <div class="paper-summary-grid">
          <div class="paper-stat"><span>Dinero inicial configurado</span><strong>${esc(configuredText)}</strong></div>
          <div class="paper-stat"><span>Capital aportado</span><strong>${isNum(p.funded_value) ? `${fmtNum(p.funded_value, 2, 2)} ${esc(quote)}` : "—"}</strong></div>
          <div class="paper-stat"><span>Saldo disponible</span><strong>${esc(balanceText)}</strong></div>
          <div class="paper-stat"><span>Posiciones abiertas / operaciones</span><strong>${fmtNum(p.open_positions, 0, 0)} / ${fmtNum(p.total_trades, 0, 0)}</strong></div>
        </div>
        <div class="live-grid paper-form">
          ${activeQuotes.map((q) => liveField(`Dinero en cartera (${q})`, `Saldo simulado en ${q}. Se guarda en state/paper/paper_settings.json y se usa al reiniciar con el botón de abajo o en el próximo arranque en modo papel.`, `<input data-paper-quote="${esc(q)}" type="number" inputmode="decimal" min="0" step="any" value="${esc(String(startingFor(q)))}" autocomplete="off">`)).join("")}
          ${liveField("Comisión simulada (% por lado)", "Comisión aplicada a cada compra y venta simulada. Se aplica al guardar, sin reiniciar la cartera.", `<input id="paper-fee-pct" type="number" inputmode="decimal" min="0" max="5" step="any" value="${esc(String(p.fee_pct))}" autocomplete="off">`)}
        </div>
        <p class="muted paper-help">Guardar ajustes aplica la comisión al momento y guarda el saldo configurado de cada cotización para futuros reinicios o cotizaciones nuevas. Para cambiar el saldo actual y empezar de cero, pulsa <strong>Reiniciar cartera</strong>: borra posiciones abiertas y cerradas, historial, curva y riesgo, y deja cada cotización con el importe indicado (puedes poner 0 en una cotización). <strong>Limpiar posiciones e historial</strong> borra lo mismo, conserva el efectivo actual en cotizaciones y reinicia el riesgo.</p>
        <div class="config-save-bar paper-actions-bar">
          <span id="paper-status" class="config-status ${state.paperError ? "error" : ""}" role="status" aria-live="polite">${esc(status)}</span>
          <div class="config-save-actions paper-actions">
            <button type="button" class="btn ghost" data-paper-save ${busy ? "disabled" : ""}>Guardar ajustes</button>
            <button type="button" class="btn ghost danger-btn" data-paper-clear ${busy || !hasHistory ? "disabled" : ""}>Limpiar posiciones e historial</button>
            <button type="button" class="btn primary" data-paper-reset ${busy ? "disabled" : ""}>Reiniciar cartera con estos importes</button>
          </div>
        </div>
      </article>`;
  }

  function readPaperForm() {
    const container = $("#paper-config");
    const feeEl = $("#paper-fee-pct");
    if (!container || !feeEl) return { error: "No se encontró el formulario de papel." };
    const fee = Number(feeEl.value);
    if (!Number.isFinite(fee) || fee < 0 || fee > 5) return { error: "La comisión simulada debe estar entre 0 y 5 % por lado." };
    const inputs = $$("[data-paper-quote]", container);
    if (!inputs.length) return { error: "No hay cotizaciones activas para configurar. Activa mercados en la pestaña Mercados." };
    const amounts = {};
    let anyPositive = false;
    for (const el of inputs) {
      const quote = String(el.dataset.paperQuote || "").toUpperCase();
      const raw = el.value.trim();
      if (raw === "") return { error: `Falta el saldo de ${quote}.` };
      const amount = Number(raw);
      if (!Number.isFinite(amount) || amount < 0) return { error: `El saldo de ${quote} no puede ser negativo.` };
      if (amount > 1000000000000) return { error: `El saldo de ${quote} es demasiado grande.` };
      if (amount > 0) anyPositive = true;
      amounts[quote] = amount;
    }
    if (!anyPositive) return { error: "Al menos una cotización debe tener un saldo mayor que 0." };
    const quote = (state.paper && state.paper.valuation_quote) || quoteAsset();
    const startingQuote = amounts[quote] > 0 ? amounts[quote] : (Object.values(amounts).find((value) => value > 0) || 0);
    return { amounts, fee, startingQuote };
  }

  async function paperRequest(path, payload, successMessage) {
    if (state.paperBusy) return;
    state.paperBusy = true;
    state.paperError = "";
    renderPaperSettings(true);
    try {
      const response = await apiFetch(path, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      state.paper = JSON.parse(text);
      state.paperBusy = false;
      state.paperError = "";
      state.closingPositions.clear();
      showToast(successMessage);
      renderPaperSettings(true);
      fetchData();
    } catch (error) {
      state.paperBusy = false;
      state.paperError = error instanceof Error && error.message ? error.message : "No se pudo actualizar la cartera de papel.";
      renderPaperSettings(true);
      showToast(state.paperError);
    }
  }

  function savePaperSettings() {
    const parsed = readPaperForm();
    if (parsed.error) { state.paperError = parsed.error; renderPaperSettings(true); showToast(parsed.error); return; }
    paperRequest("/api/paper/settings", { starting_quote: parsed.startingQuote, fee_pct: parsed.fee, starting_quotes: parsed.amounts }, "Ajustes de papel guardados");
  }

  function resetPaperAccount() {
    const parsed = readPaperForm();
    if (parsed.error) { state.paperError = parsed.error; renderPaperSettings(true); showToast(parsed.error); return; }
    const entries = Object.entries(parsed.amounts).map(([quote, amount]) => `${fmtNum(amount, 2, 2)} ${quote}`).join(" · ");
    const ok = window.confirm(`Se reiniciará la cartera papel con: ${entries}.\n\nSe borrarán todas las posiciones abiertas y cerradas, el historial de operaciones, la curva y el estado de riesgo. Esta acción no se puede deshacer.\n\n¿Continuar?`);
    if (!ok) return;
    paperRequest("/api/paper/reset", { amounts: parsed.amounts }, "Cartera papel reiniciada y posiciones/historial borrados");
  }

  function clearPaperHistory() {
    const ok = window.confirm("Se borrarán todas las posiciones abiertas y cerradas, el historial de operaciones, la curva y el estado de riesgo.\n\nLa cartera conservará el efectivo actual en cotizaciones (EUR, USDC…); las monedas de posiciones abiertas se descartan. Esta acción no se puede deshacer.\n\n¿Continuar?");
    if (!ok) return;
    paperRequest("/api/paper/clear", {}, "Posiciones abiertas, cerradas e historial borrados");
  }

  async function fetchPaper(force = false) {
    if (state.paperFetching) return;
    if (!force && Date.now() - state.paperLastFetch < 3000) return;
    state.paperFetching = true;
    try {
      const response = await apiFetch("/api/paper", { cache: "no-store" });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      state.paper = await response.json();
      state.paperError = "";
      state.paperLastFetch = Date.now();
      renderPaperSettings();
    } catch (error) {
      state.paperError = error instanceof Error && error.message ? error.message : "No se pudo consultar la cartera de papel.";
      renderPaperSettings();
    } finally {
      state.paperFetching = false;
    }
  }

  function renderExchangesManager(force = false) {
    const container = $("#exchanges-config");
    if (!container || !state.data) return;
    const e = state.exchanges;
    if (!e) {
      if (!container.innerHTML) {
        container.innerHTML = `<article class="card config-card"><h3>Exchange</h3><p class="muted">${state.exchangesError ? esc(state.exchangesError) : "Cargando catálogo de exchanges…"}</p></article>`;
      }
      return;
    }
    if (!force && container.contains(document.activeElement)) return;
    const profiles = Array.isArray(e.profiles) ? e.profiles : [];
    const busy = state.exchangesSaving;
    const status = busy ? "Guardando…" : (state.exchangesError || e.note || "");
    const cards = profiles.map((p) => {
      const isActive = p.id === e.current;
      const isSaved = p.id === e.saved;
      const canSelect = !!p.paper_supported;
      const btnLabel = isActive
        ? "Activo ahora"
        : isSaved
          ? "Guardado · se aplica al reiniciar"
          : canSelect
            ? "Usar en modo papel"
            : "Solo ficha · sin conexión";
      const disabled = busy || isActive || isSaved || !canSelect;
      const tags = (Array.isArray(p.tags) ? p.tags : []).map((tag) => `<span class="tag neutral">${esc(tag)}</span>`).join("");
      const links = [
        ["Web oficial", p.website],
        ["Documentación API", p.api_docs],
        ["Registro", p.signup],
        ["Estado del servicio", p.status],
      ].filter(([, url]) => typeof url === "string" && url.startsWith("http")).map(([label, url]) => `<a class="btn ghost btn-small" href="${esc(url)}" target="_blank" rel="noopener noreferrer">${esc(label)}</a>`).join("");
      const cardCls = ["exchange-card", "card", isActive ? "exchange-active" : "", isSaved && !isActive ? "exchange-saved" : "", !canSelect ? "exchange-info-only" : ""].join(" ");
      return `<article class="${cardCls}">
        <div class="exchange-card-head">
          <div>
            <div class="exchange-title-row"><h3>${esc(p.name)}</h3><span class="exchange-id">${esc(p.id)}</span></div>
            <p class="exchange-sub">${esc(p.country)} · desde ${esc(String(p.founded ?? "—"))}${p.eu_available ? " · disponible en la UE" : ""}</p>
          </div>
          <div class="exchange-badges">
            ${isActive ? '<span class="tag up">Activo</span>' : ""}
            ${isSaved && !isActive ? '<span class="tag warn">Guardado para reiniciar</span>' : ""}
            <span class="tag ${p.paper_supported ? "accent" : "neutral"}">${p.paper_supported ? "Datos públicos · paper" : "Solo ficha informativa"}</span>
            ${p.live_supported ? '<span class="tag down">Live disponible</span>' : ""}
          </div>
        </div>
        <div class="exchange-tags">${tags}</div>
        <dl class="exchange-facts">
          <div><dt>Regulación</dt><dd>${esc(p.regulated)}</dd></div>
          <div><dt>Comisiones spot</dt><dd>${esc(fmtNum(p.maker_pct, 3, 3))} % maker · ${esc(fmtNum(p.taker_pct, 3, 3))} % taker<br><small>${esc(p.fee_note)}</small></dd></div>
          <div><dt>Pares spot</dt><dd>${esc(p.spot_pairs)}</dd></div>
          <div><dt>Cotizaciones</dt><dd>${esc((Array.isArray(p.quotes) ? p.quotes : []).join(", "))}</dd></div>
          <div><dt>KYC</dt><dd>${esc(p.kyc)}</dd></div>
          <div><dt>SEPA</dt><dd>${esc(p.sepa)}</dd></div>
          <div><dt>Testnet / demo</dt><dd>${esc(p.testnet)}</dd></div>
          <div><dt>Límite de API</dt><dd>${esc(p.rate_limit)}</dd></div>
          <div><dt>API pública</dt><dd><code>${esc(p.api_public)}</code></dd></div>
          <div><dt>Notas</dt><dd>${esc(p.notes)}</dd></div>
        </dl>
        <div class="exchange-card-actions">
          <div class="exchange-links">${links}</div>
          <button type="button" class="btn ${canSelect && !isActive && !isSaved ? "primary" : "ghost"}" data-exchange-select="${esc(p.id)}" ${disabled ? "disabled" : ""}>${esc(btnLabel)}</button>
        </div>
      </article>`;
    }).join("");
    container.innerHTML = `
      <article class="card config-card exchanges-head">
        <div class="card-head">
          <div>
            <div class="eyebrow">Exchange</div>
            <h2>Exchange activo y catálogo de fichas</h2>
            <p class="card-sub">Puedes probar otros exchanges en modo papel con datos públicos reales. El cambio se guarda en <code>execution.json</code> y se aplica al reiniciar el bot.</p>
          </div>
          <div class="exchanges-status-tags">
            <span class="tag up">Activo: ${esc(e.active_name || e.current)}</span>
            <span class="tag neutral">Guardado: ${esc(e.saved_name || e.saved)}</span>
          </div>
        </div>
        ${e.restart_required ? `<div class="live-banner warn"><strong>Cambio de exchange pendiente:</strong> has guardado <strong>${esc(e.saved_name || e.saved)}</strong>, pero la sesión activa sigue con <strong>${esc(e.active_name || e.current)}</strong>. Reinicia el bot para aplicar el cambio; hasta entonces los datos, mercados y cartera siguen siendo los del exchange activo.</div>` : ""}
        ${Number(e.open_positions) > 0 ? `<div class="live-banner warn"><strong>Hay ${fmtNum(e.open_positions, 0, 0)} posiciones abiertas.</strong> Para cambiar de exchange primero vacíalas desde la pestaña <strong>Paper → Limpiar posiciones e historial</strong> o ciérralas desde Posiciones.</div>` : ""}
        <div class="live-banner"><strong>Solo datos públicos:</strong> todos los exchanges con conexión implementada (Bitvavo, Kraken, Binance, OKX, KuCoin, Bybit y Bitstamp) funcionan en modo papel con precios reales. El envío de órdenes reales (modo live) solo está disponible en Bitvavo. Las fichas de Coinbase, Bitget, Gate y MEXC son informativas.</div>
      </article>
      <div class="exchange-grid">${cards || '<p class="muted">No hay fichas de exchange.</p>'}</div>
      <p class="config-status ${state.exchangesError ? "error" : ""}" id="exchanges-status" role="status" aria-live="polite">${esc(status)}</p>`;
  }

  async function fetchExchanges(force = false) {
    if (state.exchangesFetching) return;
    if (!force && Date.now() - state.exchangesLastFetch < 8000) return;
    state.exchangesFetching = true;
    try {
      const response = await apiFetch("/api/exchanges", { cache: "no-store" });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      state.exchanges = await response.json();
      state.exchangesError = "";
      state.exchangesLastFetch = Date.now();
      renderExchangesManager();
    } catch (error) {
      state.exchangesError = error instanceof Error && error.message ? error.message : "No se pudo cargar el catálogo de exchanges.";
      renderExchangesManager();
    } finally {
      state.exchangesFetching = false;
    }
  }

  async function selectExchange(id) {
    if (!state.exchanges || state.exchangesSaving) return;
    const profile = (state.exchanges.profiles || []).find((p) => p.id === id);
    if (!profile || !profile.paper_supported) return;
    const ok = window.confirm(`¿Guardar ${profile.name} como exchange para el próximo reinicio?\n\nLa sesión activa sigue en ${state.exchanges.active_name}. El cambio se aplica cuando reinicies el bot; en modo papel usará los precios y mercados públicos reales de ${profile.name}.`);
    if (!ok) return;
    state.exchangesSaving = true;
    state.exchangesError = "";
    renderExchangesManager(true);
    try {
      const response = await apiFetch("/api/exchanges", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ exchange: id }),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      state.exchanges = JSON.parse(text);
      state.exchangesSaving = false;
      state.exchangesError = "";
      if (state.data && state.data.config) state.data.config.saved_exchange = state.exchanges.saved;
      showToast(`${profile.name} guardado como exchange; reinicia el bot para aplicarlo`);
      renderExchangesManager(true);
    } catch (error) {
      state.exchangesSaving = false;
      state.exchangesError = error instanceof Error && error.message ? error.message : "No se pudo guardar el exchange.";
      renderExchangesManager(true);
      showToast(state.exchangesError);
    }
  }

  // ---------- Pausa y uso real (paper/live) ----------
  async function togglePause() {
    if (!state.data || !state.data.bot.running || state.pauseBusy) return;
    const target = !state.data.bot.paused;
    state.pauseBusy = true;
    renderChrome();
    try {
      const response = await apiFetch("/api/control", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ paused: target }),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      const result = JSON.parse(text);
      state.pauseBusy = false;
      state.data.bot.paused = !!result.paused;
      state.data.bot.paused_at = result.paused ? (state.data.bot.paused_at || new Date().toISOString()) : null;
      if (!result.paused) state.data.bot.next_scan_at = null;
      renderChrome();
      renderActiveView();
      showToast(result.paused
        ? "Bot en pausa: sin escaneos ni compras nuevas; las posiciones abiertas siguen vigiladas"
        : "Bot reanudado: escaneo inmediato forzado");
      fetchData();
    } catch (error) {
      state.pauseBusy = false;
      renderChrome();
      const message = error instanceof Error && error.message ? error.message : "Error de conexión";
      showToast(`No se pudo ${target ? "pausar" : "reanudar"} el bot: ${message}`);
    }
  }

  function liveField(label, tip, control) {
    return `<label class="config-field"><span class="config-label">${esc(label)} ${tooltipHtml(tip)}</span>${control}</label>`;
  }

  function updateLiveBar() {
    const container = $("#live-config");
    if (!container) return;
    const status = $("#live-status", container);
    if (!status) return;
    const busy = state.liveSaving;
    const dirty = state.liveDirty;
    status.textContent = busy ? "Guardando…" : (state.liveError || (dirty ? "Cambios sin guardar" : "Sin cambios pendientes"));
    status.classList.toggle("error", !busy && Boolean(state.liveError));
    status.classList.toggle("dirty", !busy && !state.liveError && dirty);
    $$("[data-live-save]", container).forEach((btn) => { btn.disabled = busy || !dirty; });
    $$("[data-live-discard]", container).forEach((btn) => { btn.disabled = busy || !dirty; });
  }

  function renderLiveSettings(force = false) {
    const data = state.data;
    if (!data) return;
    const container = $("#live-config");
    if (!container) return;
    if (!force && (state.liveDirty || container.contains(document.activeElement) || container.matches(":hover"))) {
      updateLiveBar();
      return;
    }
    const c = data.config;
    const savedMode = c.saved_mode || c.mode;
    const activeMode = c.mode;
    const savedIsLive = savedMode === "live";
    const activeIsLive = activeMode === "live";
    const savedLabel = savedIsLive ? "live (dinero real)" : "paper (simulado)";
    const activeLabel = activeIsLive ? "live (dinero real)" : "paper (simulado)";
    let bannerCls = "";
    let bannerText = "";
    if (savedMode !== activeMode) {
      bannerCls = "warn";
      bannerText = `<strong>Cambio de modo pendiente:</strong> has guardado <strong>${savedLabel}</strong>, pero la sesión activa sigue en <strong>${activeLabel}</strong>. Reinicia el bot para aplicarlo; hasta entonces no se tocan las posiciones ni la wallet actuales.`;
    } else if (activeIsLive) {
      bannerCls = "danger";
      bannerText = "<strong>Modo live activo: dinero real.</strong> Se envían órdenes de mercado reales a Bitvavo con tu saldo real. El modo solo cambia al reiniciar; las credenciales guardadas se usan al arrancar.";
    } else {
      bannerText = "<strong>Modo papel activo:</strong> no se envían órdenes reales. Puedes preparar aquí las credenciales y el modo para el próximo reinicio; los cambios de modo o de claves no afectan a la sesión en curso.";
    }
    const credsNote = c.live_configured
      ? `Credenciales guardadas: <code>${esc(c.live_api_key_masked || "••••")}</code> · operator ID <code>${esc(String(c.live_operator_id ?? "—"))}</code>. El secreto nunca se vuelve a mostrar; deja API key y API secret vacíos para conservar las actuales.`
      : "Aún no hay credenciales live guardadas. Para activar el modo live necesitas API key, API secret y operator ID; si eliges paper puedes guardar solo el modo.";
    const busy = state.liveSaving;
    const dirty = state.liveDirty;
    const modeTip = tooltipHtml("Paper usa wallet y órdenes simuladas; live envía órdenes reales a Bitvavo. El modo guardado se aplica al reiniciar y cada modo usa su propia carpeta de estado (state/paper o state/live).");
    const keyTip = tooltipHtml("API key de Bitvavo con permisos de lectura y negociación. Se guarda en state/live/secrets.json con permisos 0600 y nunca se muestra completa ni se escribe en los logs.");
    const secretTip = tooltipHtml("API secret de Bitvavo. Se usa solo para firmar peticiones privadas (HMAC-SHA256); nunca se muestra ni se registra.");
    const opTip = tooltipHtml("operatorId obligatorio de Bitvavo para crear y cancelar órdenes (entero positivo).");
    const feeTip = tooltipHtml("Comisión estimada por lado para márgenes y PnL abierto en modo live; las comisiones reales salen de los fills (por defecto 0,25 %).");
    const keyPlaceholder = c.live_configured ? "Dejar vacío para conservar" : "Pega tu API key";
    const secretPlaceholder = c.live_configured ? "Dejar vacío para conservar" : "Pega tu API secret";
    container.innerHTML = `
      <article class="card config-card live-card ${savedIsLive ? "live-saved" : ""} ${activeIsLive ? "live-active" : ""}">
        <div class="card-head">
          <div>
            <div class="eyebrow">Configuración de uso real</div>
            <h3>${ICONS.shield} Uso real (modo live)</h3>
          </div>
          <span class="tag ${activeIsLive ? "down" : "up"}">${activeIsLive ? "Live activo · dinero real" : "Paper activo · seguro"}</span>
        </div>
        <div class="live-banner ${bannerCls}">${bannerText}</div>
        <div class="live-grid">
          <div class="config-field live-mode-field">
            <span class="config-label">Modo de uso ${modeTip}</span>
            <div class="live-mode-options" role="radiogroup" aria-label="Modo de uso">
              <label class="live-mode-option"><input type="radio" name="live-mode" value="paper" ${!savedIsLive ? "checked" : ""}><span><strong>Paper</strong><small>Simulado, sin dinero real</small></span></label>
              <label class="live-mode-option live-choice"><input type="radio" name="live-mode" value="live" ${savedIsLive ? "checked" : ""}><span><strong>Live</strong><small>Órdenes reales en Bitvavo</small></span></label>
            </div>
          </div>
          ${liveField("API key", keyTip, `<input type="password" data-live-field="api_key" value="" placeholder="${esc(keyPlaceholder)}" autocomplete="new-password" spellcheck="false">`)}
          ${liveField("API secret", secretTip, `<input type="password" data-live-field="api_secret" value="" placeholder="${esc(secretPlaceholder)}" autocomplete="new-password" spellcheck="false">`)}
          ${liveField("Operator ID", opTip, `<input type="number" min="1" step="1" inputmode="numeric" data-live-field="operator_id" value="${esc(c.live_operator_id === null || c.live_operator_id === undefined ? "" : String(c.live_operator_id))}" placeholder="p. ej. 12345" autocomplete="off">`)}
          ${liveField("Comisión estimada live (% por lado)", feeTip, `<input type="number" inputmode="decimal" step="any" min="0" max="5" data-live-field="live_fee_pct" value="${esc(String(c.live_fee_pct ?? 0.25))}" autocomplete="off">`)}
        </div>
        <p class="config-edit-intro live-creds-note">${credsNote} También puedes usar las variables de entorno <code>BITVAVO_API_KEY</code>, <code>BITVAVO_API_SECRET</code> y <code>BITVAVO_OPERATOR_ID</code> si no hay archivo guardado.</p>
        <div class="live-banner warn live-warning"><strong>Dinero real:</strong> el modo live envía órdenes de mercado reales y no se puede cambiar en caliente. El cambio de modo se aplica al reiniciar y nunca mezcla el estado de paper con el de live. Empieza con importes pequeños.</div>
        <div class="config-save-bar live-save-bar">
          <span id="live-status" class="config-status" role="status" aria-live="polite"></span>
          <div class="config-save-actions">
            <button type="button" class="btn ghost" data-live-discard ${busy || !dirty ? "disabled" : ""}>Descartar</button>
            <button type="button" class="btn primary" data-live-save ${busy || !dirty ? "disabled" : ""}>Guardar uso real</button>
          </div>
        </div>
      </article>`;
    updateLiveBar();
  }

  function readLiveForm() {
    const container = $("#live-config");
    if (!container || !state.data) return { error: "No se encontró el formulario de uso real." };
    const c = state.data.config;
    const modeEl = $('input[name="live-mode"]:checked', container);
    const mode = modeEl ? modeEl.value : "paper";
    const value = (field) => {
      const el = $(`[data-live-field="${field}"]`, container);
      return el ? el.value.trim() : "";
    };
    const apiKey = value("api_key");
    const apiSecret = value("api_secret");
    if (Boolean(apiKey) !== Boolean(apiSecret)) {
      return { error: "Introduce la API key y el API secret juntos, o deja ambos vacíos." };
    }
    const operatorRaw = value("operator_id");
    let operatorId = null;
    if (operatorRaw !== "") {
      const parsed = Number(operatorRaw);
      if (!Number.isInteger(parsed) || parsed <= 0) {
        return { error: "El operator ID debe ser un entero mayor que 0." };
      }
      operatorId = parsed;
    }
    if (apiKey && operatorId === null && !c.live_configured) {
      return { error: "Introduce también el operator ID de Bitvavo para guardar las credenciales." };
    }
    if (mode === "live" && !c.live_configured && !apiKey) {
      return { error: "Para activar el modo live necesitas API key, API secret y operator ID." };
    }
    const feeRaw = value("live_fee_pct");
    const fee = Number(feeRaw);
    if (feeRaw === "" || !Number.isFinite(fee) || fee < 0 || fee > 5) {
      return { error: "La comisión estimada live debe ser un número entre 0 y 5." };
    }
    const payload = { mode, live_fee_pct: fee };
    if (apiKey && apiSecret) {
      payload.api_key = apiKey;
      payload.api_secret = apiSecret;
    }
    if (operatorId !== null) payload.operator_id = operatorId;
    return { payload };
  }

  async function saveLiveSettings() {
    if (state.liveSaving || !state.data) return;
    const parsed = readLiveForm();
    if (parsed.error) {
      state.liveError = parsed.error;
      updateLiveBar();
      showToast(parsed.error);
      return;
    }
    const previousSaved = state.data.config.saved_mode || state.data.config.mode;
    state.liveSaving = true;
    state.liveError = "";
    updateLiveBar();
    try {
      const response = await apiFetch("/api/execution", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(parsed.payload),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      const updated = JSON.parse(text);
      state.data.config = updated;
      if (state.data.bot) state.data.bot.fee_pct = updated.fee_pct;
      state.liveSaving = false;
      state.liveDirty = false;
      state.liveError = "";
      renderLiveSettings(true);
      renderChrome();
      renderActiveView();
      const modeChanged = updated.saved_mode !== previousSaved;
      showToast(modeChanged ? "Uso real guardado: el cambio de modo se aplicará al reiniciar" : "Configuración de uso real guardada");
      fetchData();
    } catch (error) {
      state.liveSaving = false;
      state.liveError = error instanceof Error && error.message ? error.message : "No se pudo guardar el uso real.";
      updateLiveBar();
      showToast(state.liveError);
    }
  }

  // ---------- Ayuda ----------
  function renderHelp() {
    const c = state.data.config;
    const summary = [
      `score ≥ ${fmtNum(c.min_score, 1, 1)}`,
      `RSI ${fmtNum(c.min_rsi, 1, 1)}–${fmtNum(c.max_rsi, 1, 1)}`,
      `volumen relativo ≥ ×${fmtNum(c.min_volume_ratio, 2, 2)}`,
      `ATR ${fmtNum(c.min_atr_pct, 2, 2)}–${fmtNum(c.max_atr_pct, 2, 2)} %`,
      c.require_uptrend ? "solo tendencia alcista (bajista bloqueada)" : "tendencia bajista bloqueada; alcista opcional",
      `spread ≤ ${fmtPct(c.max_spread_pct, 2, false)}`,
      `deslizamiento de compra ≤ ${fmtPct(c.max_slippage_pct, 2, false)}`,
      `riesgo nominal ${fmtPct(c.risk_per_trade_pct, 2, false)} (real ≤ tope × stop)`,
      `máx. ${c.max_open_positions} posiciones abiertas`,
      `${c.max_new_positions_per_scan} compra${c.max_new_positions_per_scan === 1 ? "" : "s"} por escaneo`,
      `comisión ${fmtPct(c.fee_pct, 2, false)} por lado`,
    ].join(" · ");
    const summaryEl = $("#help-live-summary");
    if (summaryEl) summaryEl.textContent = summary;

    const items = [
      ["Modo de ejecución activo", "TRADING_MODE / state/execution.json", c.mode === "live" ? "live · dinero real" : "paper · simulado"],
      ["Modo guardado para el próximo reinicio", "state/execution.json", c.saved_mode],
      ["Credenciales live", "state/live/secrets.json", c.live_configured ? `Configuradas (${c.live_api_key_masked || "clave oculta"})` : "No configuradas"],
      ["Cotizaciones activas", "state/<modo>/exchanges/<exchange>.json", (c.quote_assets || [c.quote_asset]).join(", ")],
      ["Moneda de valoración", "QUOTE_ASSET", `${c.quote_asset} · métricas agregadas convertidas con el par del exchange`],
      ["Comisión efectiva por lado", "PAPER_FEE_PCT / LIVE_FEE_PCT", `${fmtPct(c.fee_pct, 2, false)}${c.mode === "live" ? " (estimada; real según fills)" : ""}`],
      ["Comisión estimada live", "LIVE_FEE_PCT", fmtPct(c.live_fee_pct, 2, false)],
      ["Saldo inicial simulado", "PAPER_STARTING_QUOTE", fmtMoney(c.starting_quote)],
      ["Escaneo del mercado", "SCAN_INTERVAL_SECS", `cada ${c.scan_interval_secs} s`],
      ["Revisión de ventas", "SELL_CHECK_INTERVAL_SECS", `cada ${c.sell_check_interval_secs} s`],
      ["Latido de posiciones", "HEARTBEAT_INTERVAL_SECS", `cada ${c.heartbeat_interval_secs} s`],
      ["Reconciliación live", "RECONCILE_INTERVAL_SECS", `cada ${c.reconcile_interval_secs} s`],
      ["Volumen mínimo 24 h", "MIN_QUOTE_VOLUME", fmtMoney(c.min_quote_volume)],
      ["Candidatos por escaneo", "MAX_CANDIDATES", `${c.max_candidates}`],
      ["Temporalidad y velas", "ANALYSIS_INTERVAL / ANALYSIS_CANDLES", `${c.analysis_interval} · ${c.analysis_candles} velas cerradas`],
      ["Score técnico mínimo", "MIN_SCORE", fmtNum(c.min_score, 1, 1)],
      ["RSI permitido", "MIN_RSI / MAX_RSI", `${fmtNum(c.min_rsi, 1, 1)} – ${fmtNum(c.max_rsi, 1, 1)}`],
      ["Volumen relativo mínimo", "MIN_VOLUME_RATIO", `×${fmtNum(c.min_volume_ratio, 2, 2)}`],
      ["ATR % permitido", "MIN_ATR_PCT / MAX_ATR_PCT", `${fmtNum(c.min_atr_pct, 2, 2)} – ${fmtNum(c.max_atr_pct, 2, 2)} %`],
      ["Spread máximo de entrada", "MAX_SPREAD_PCT", fmtPct(c.max_spread_pct, 2, false)],
      ["Deslizamiento máximo de compra", "MAX_SLIPPAGE_PCT", fmtPct(c.max_slippage_pct, 2, false)],
      ["Exigir tendencia alcista", "REQUIRE_UPTREND", c.require_uptrend ? "Sí (solo alcista)" : "No (bajista siempre bloqueada)"],
      ["Máximo de posiciones abiertas", "MAX_OPEN_POSITIONS", `${c.max_open_positions}`],
      ["Máximo de compras por escaneo", "MAX_NEW_POSITIONS_PER_SCAN", `${c.max_new_positions_per_scan}`],
      ["Riesgo nominal por operación", "RISK_PER_TRADE_PCT", fmtPct(c.risk_per_trade_pct, 2, false)],
      ["Tamaño máximo de posición", "MAX_POSITION_PCT", fmtPct(c.max_position_pct, 2, false)],
      ["Orden mínima de compra", "MIN_ORDER_QUOTE", fmtMoney(c.min_order_quote)],
      ["Margen de compra", "BUY_BUFFER_PCT", fmtPct(c.buy_buffer_pct, 2, false)],
      ["Multiplicador ATR del stop", "STOP_ATR_MULTIPLIER", `×${fmtNum(c.stop_atr_multiplier, 2, 2)}`],
      ["Distancia mínima al stop", "MIN_STOP_PCT", fmtPct(c.min_stop_pct, 2, false)],
      ["Distancia máxima al stop", "MAX_STOP_PCT", fmtPct(c.max_stop_pct, 2, false)],
      ["Ratio riesgo/beneficio", "RISK_REWARD_RATIO", `1 : ${fmtNum(c.risk_reward_ratio, 2, 2)}`],
      ["Trailing stop", "TRAILING_STOP_PCT", c.trailing_stop_pct > 0 ? `${fmtPct(c.trailing_stop_pct, 2, false)} desde el máximo` : "Desactivado"],
      ["Punto de equilibrio", "BREAKEVEN_AT_R", `${fmtNum(c.breakeven_at_r, 2, 2)} R`],
      ["Enfriamiento tras stop loss", "COOLDOWN_AFTER_STOP_MINUTES", c.cooldown_after_stop_minutes > 0 ? `${c.cooldown_after_stop_minutes} min` : "Desactivado"],
      ["Pérdida diaria máxima", "MAX_DAILY_LOSS_PCT", c.max_daily_loss_pct > 0 ? fmtPct(c.max_daily_loss_pct, 2, false) : "Desactivado"],
      ["Drawdown máximo", "MAX_DRAWDOWN_PCT", c.max_drawdown_pct > 0 ? fmtPct(c.max_drawdown_pct, 2, false) : "Desactivado"],
      ["Mercados seleccionados", "Configuración → Mercados", `${data.bot.tracked_symbols} pares activos en ${(c.quote_assets || [c.quote_asset]).join(", ")}`],
    ];
    const grid = $("#help-active-config");
    if (grid) {
      grid.innerHTML = items.map(([label, key, value]) => `
        <div class="help-config-item">
          <span class="help-config-label">${esc(label)} <code>${esc(key)}</code></span>
          <strong>${esc(value)}</strong>
        </div>`).join("");
    }
  }

  // ---------- Aprendizaje ----------
  function fmtSigned(v, digits = 2) {
    if (!isNum(v)) return "—";
    return `${v > 0 ? "+" : v < 0 ? "−" : ""}${nf(digits, digits).format(Math.abs(v))}`;
  }
  function fmtProfitFactor(pf, wins) {
    if (!isNum(pf)) return "—";
    if (wins > 0 && pf >= 3) return "∞";
    return fmtNum(pf, 2, 2);
  }
  function learningStatusLabel(status) {
    switch (status) {
      case "running": return ["En curso", "info"];
      case "finished": return ["Terminada", "up"];
      case "stopped": return ["Detenida", "warn"];
      case "insufficient_sample": return ["Sin muestra suficiente", "warn"];
      case "rate_limited": return ["Límite de API", "warn"];
      case "error": return ["Error", "down"];
      default: return [status || "—", "neutral"];
    }
  }
  function learningValidationLabel(status) {
    switch (status) {
      case "passed": return "Superada";
      case "failed": return "No supera el control";
      case "insufficient_sample": return "Sin muestra suficiente";
      case "rate_limited": return "Límite de API";
      case "skipped": return "No realizada";
      default: return status || "—";
    }
  }
  function learningCandStatus(cand, minTrades = 1) {
    const status = cand && cand.status ? cand.status : "";
    if (status === "early_exit") return ["Salida temprana", "down"];
    if (status === "rate_limited") return ["Límite API", "down"];
    if (status === "stopped") return ["Detenida", "warn"];
    const trades = Number(cand && cand.trades) || 0;
    const reason = String((cand && cand.invalid_reason) || "");
    if (reason.includes("errores de API")) return ["Inválido", "warn"];
    if ((cand && cand.valid === false) || trades < minTrades) {
      return reason.startsWith("muestra insuficiente") || status === "ok" || status === "target_reached"
        ? ["Sin muestra", "warn"]
        : ["Inválido", "warn"];
    }
    if (status === "ok" || status === "target_reached") return ["OK", "up"];
    return [status || "—", "down"];
  }
  function learningConfigEntries(cfg, quote) {
    if (!cfg || typeof cfg !== "object") return [];
    return [
      ["Score mínimo", fmtNum(cfg.min_score, 1, 1)],
      ["RSI permitido", `${fmtNum(cfg.min_rsi, 1, 1)} – ${fmtNum(cfg.max_rsi, 1, 1)}`],
      ["Volumen relativo", `×${fmtNum(cfg.min_volume_ratio, 2, 2)}`],
      ["ATR permitido", `${fmtNum(cfg.min_atr_pct, 2, 2)} – ${fmtNum(cfg.max_atr_pct, 2, 2)} %`],
      ["Spread máximo", fmtPct(cfg.max_spread_pct, 2, false)],
      ["Deslizamiento máximo", fmtPct(cfg.max_slippage_pct, 2, false)],
      ["Exigir tendencia alcista", cfg.require_uptrend ? "Sí" : "No"],
      ["Riesgo por operación", fmtPct(cfg.risk_per_trade_pct, 2, false)],
      ["Posición máxima", fmtPct(cfg.max_position_pct, 2, false)],
      ["Posiciones abiertas", String(cfg.max_open_positions ?? "—")],
      ["Compras por escaneo", String(cfg.max_new_positions_per_scan ?? "—")],
      ["Pérdida diaria máxima", fmtPct(cfg.max_daily_loss_pct, 2, false)],
      ["Drawdown máximo", fmtPct(cfg.max_drawdown_pct, 2, false)],
      ["Enfriamiento tras stop", `${cfg.cooldown_after_stop_minutes ?? "—"} min`],
      ["Multiplicador ATR stop", `×${fmtNum(cfg.stop_atr_multiplier, 2, 2)}`],
      ["Stop mínimo / máximo", `${fmtNum(cfg.min_stop_pct, 2, 2)} – ${fmtNum(cfg.max_stop_pct, 2, 2)} %`],
      ["Ratio riesgo/beneficio", `1 : ${fmtNum(cfg.risk_reward_ratio, 2, 2)}`],
      ["Trailing stop", cfg.trailing_stop_pct > 0 ? fmtPct(cfg.trailing_stop_pct, 2, false) : "Desactivado"],
      ["Punto de equilibrio", `${fmtNum(cfg.breakeven_at_r, 2, 2)} R`],
      ["Orden mínima", `${fmtNum(cfg.min_order_quote, 2, 2)} ${quote || ""}`.trim()],
      ["Margen de compra", fmtPct(cfg.buy_buffer_pct, 2, false)],
    ];
  }
  function selectedLearningRun() {
    const runs = state.learning && Array.isArray(state.learning.runs) ? state.learning.runs : [];
    if (!runs.length) return null;
    return runs.find((r) => r.id === state.learningRunId) || runs[0];
  }
  function learningJobInfo(job) {
    switch (job && job.status) {
      case "running": return ["En curso", "info"];
      case "exited": return ["Terminada", "up"];
      case "failed": return ["Error", "down"];
      case "stopped": return ["Detenida", "warn"];
      default: return [job && job.status ? job.status : "Sin ejecución", "neutral"];
    }
  }

  function learningLauncherHtml() {
    const l = state.learning || {};
    const job = l.job || null;
    const f = state.learningForm;
    const running = !!job && job.status === "running";
    const hasActive = !!l.has_active_run;
    const scriptOk = l.script_available !== false;
    const binOk = l.bot_bin_available !== false;
    const launching = state.learningLaunching;
    const stopping = state.learningStopping;
    const blocked = running || hasActive || launching || !scriptOk || !binOk;
    const [jobLabel, jobCls] = learningJobInfo(job);
    const field = (name, label, tip, attrs, type = "number") => `
      <label class="config-field">
        <span class="config-label">${esc(label)} ${tooltipHtml(tip)}</span>
        <input type="${type}" ${type === "number" ? 'inputmode="decimal"' : ""} data-learning-field="${esc(name)}" value="${esc(String(f[name] ?? ""))}" autocomplete="off" ${attrs}>
      </label>`;
    let warnings = "";
    if (!scriptOk) warnings += `<div class="live-banner danger"><strong>Falta scripts/learning.py</strong> en la carpeta del proyecto; no se puede lanzar el aprendizaje.</div>`;
    if (!binOk) warnings += `<div class="live-banner danger"><strong>Falta el binario del bot.</strong> Compila con <code>cargo build --release</code> antes de lanzar aprendizaje desde el panel.</div>`;
    if (hasActive) warnings += `<div class="live-banner warn"><strong>Ya hay una ejecución activa:</strong> ${esc(l.active_run_lock || "run.lock detectado")}. Espera a que termine o detenla antes de lanzar otra.</div>`;
    if (state.learningActionError) warnings += `<div class="live-banner danger">${esc(state.learningActionError)}</div>`;
    let jobHtml = `<p class="learning-hint">Aún no has lanzado ninguna ejecución desde este panel. Puedes lanzar una con el formulario o seguir usando <code>python3 scripts/learning.py</code> por terminal; las ejecuciones externas aparecen en el histórico.</p>`;
    if (job) {
      const params = job.params || {};
      const started = job.started_at ? fmtDateTime(job.started_at) : "—";
      const finished = job.finished_at ? fmtDateTime(job.finished_at) : "—";
      jobHtml = `
        <div class="learning-job-head">
          <div>
            <div class="eyebrow">Ejecución lanzada desde el panel</div>
            <h3>${esc(job.run_id)}</h3>
            <p class="muted">PID ${esc(String(job.pid ?? "—"))} · inicio ${esc(started)}${job.finished_at ? ` · fin ${esc(finished)}` : ""}${job.exit_code !== null && job.exit_code !== undefined ? ` · código ${esc(String(job.exit_code))}` : ""}</p>
          </div>
          <span class="tag ${jobCls}">${esc(jobLabel)}</span>
        </div>
        <div class="learning-job-params">
          <span>${esc(fmtNum(params.hours, 1, 2))} h</span>
          <span>${esc(String(params.instances ?? "—"))} instancias</span>
          <span>${esc(String(params.generation_hours ?? "—"))} h/generación</span>
          <span>${esc(params.quote || "—")}</span>
          <span>mín. ${esc(String(params.min_trades ?? "—"))} trades</span>
          <span>puerto base ${esc(String(params.base_port ?? "—"))}</span>
        </div>
        ${job.error ? `<div class="live-banner danger">${esc(job.error)}</div>` : ""}
        <div class="learning-job-paths"><span>Carpeta: <code>${esc(job.run_dir || "—")}</code></span><span>Log: <code>${esc(job.log_path || "—")}</code></span></div>
        <div class="learning-log-wrap">
          <div class="learning-log-head"><span>Salida reciente del proceso</span><span class="tag ${jobCls}">${esc(jobLabel)}</span></div>
          <pre class="learning-log" id="learning-log" aria-label="Log de la ejecución de aprendizaje">${esc(job.log_tail || "Sin salida todavía…")}</pre>
        </div>`;
    }
    return `
      <article class="card learning-launcher-card">
        <div class="card-head">
          <div>
            <div class="eyebrow">Lanzar aprendizaje</div>
            <h2>Configurar y lanzar una generación</h2>
            <p class="card-sub">Lanza <code>scripts/learning.py</code> en segundo plano. Cada instancia usa estado y puerto propios en modo papel, sin claves live y sin tocar la instancia activa. El progreso se lee de <code>learning/</code> y del log de la ejecución.</p>
          </div>
          <span class="tag ${job ? jobCls : "neutral"}">${job ? esc(jobLabel) : "Sin ejecución"}</span>
        </div>
        ${warnings}
        <div class="live-grid learning-form-grid">
          ${field("hours", "Duración total (h)", "Tiempo total de la ejecución de aprendizaje (0,02 a 168 h). La generación termina antes si se alcanza el objetivo de operaciones en todas las instancias.", 'min="0.02" max="168" step="any"')}
          ${field("generation_hours", "Horas por generación", "Duración de cada ventana de papel. Debe ser mayor que 0 y no superar la duración total.", 'min="0.01" step="any"')}
          ${field("instances", "Instancias en paralelo", "Candidatos que se ejecutan a la vez (1 a 8). Cada uno usa un puerto consecutivo desde el puerto base.", 'min="1" max="8" step="1"')}
          ${field("quote", "Cotización", "Moneda cotizada de las instancias de papel (por ejemplo USDC o EUR).", 'list="learning-quotes" spellcheck="false"', "text")}
          ${field("min_trades", "Mínimo de operaciones", "Mínimo de operaciones cerradas para considerar válido un candidato. Por debajo se marca sin muestra suficiente.", 'min="0" max="10000" step="1"')}
          ${field("target_trades", "Objetivo de operaciones", "Número de operaciones cerradas que hace terminar una ventana de generación antes de tiempo.", 'min="0" max="10000" step="1"')}
        </div>
        <datalist id="learning-quotes"><option value="USDC"></option><option value="EUR"></option></datalist>
        <details class="learning-advanced" ${state.learningAdvancedOpen ? "open" : ""}>
          <summary>Ajustes avanzados (validación, puertos, límite de API y caché)</summary>
          <div class="live-grid learning-form-grid">
            ${field("validation_hours", "Horas de validación final", "Duración de la validación final del mejor candidato contra el perfil por defecto (0 a 24 h; 0 la omite).", 'min="0" max="24" step="any"')}
            ${field("base_port", "Puerto base", "Primer puerto de las instancias de aprendizaje. Cada instancia suma uno; evita el puerto de la instancia activa (1024 o mayor).", 'min="1024" max="65535" step="1"')}
            ${field("min_rate_limit", "Límite de API mínimo", "Espacio mínimo reservado por instancia en el limitador de peticiones del exchange.", 'min="0" max="100000" step="1"')}
            ${field("cache_ttl", "Caché de datos (s)", "Segundos que se reutilizan velas, tickers y libros entre instancias (0 a 120).", 'min="0" max="120" step="any"')}
          </div>
        </details>
        <div class="config-save-bar learning-launch-bar">
          <span class="config-status" role="status" aria-live="polite">${launching ? "Lanzando aprendizaje…" : running ? "Ejecución en curso; puedes detenerla o seguir el log." : hasActive ? "Hay una ejecución activa; espera a que termine." : !scriptOk || !binOk ? "Falta el script o el binario del bot." : "Listo para lanzar en segundo plano."}</span>
          <div class="config-save-actions">
            <button type="button" class="btn ghost danger-btn" data-learning-stop ${!running || stopping ? "disabled" : ""}>${stopping ? "Deteniendo…" : "Detener"}</button>
            <button type="button" class="btn primary" data-learning-start ${blocked ? "disabled" : ""}>${launching ? "Lanzando…" : "Lanzar generación"}</button>
          </div>
        </div>
        ${jobHtml}
      </article>`;
  }

  async function startLearning() {
    if (state.learningLaunching) return;
    const f = state.learningForm;
    const num = (key) => Number(String(f[key] ?? "").trim());
    const int = (key) => Math.trunc(num(key));
    const payload = {
      hours: num("hours"),
      generation_hours: num("generation_hours"),
      instances: int("instances"),
      quote: String(f.quote || "").trim().toUpperCase(),
      min_trades: int("min_trades"),
      target_trades: int("target_trades"),
      validation_hours: num("validation_hours"),
      base_port: int("base_port"),
      min_rate_limit: int("min_rate_limit"),
      cache_ttl: num("cache_ttl"),
    };
    const numericKeys = Object.keys(payload).filter((key) => typeof payload[key] === "number");
    if (numericKeys.some((key) => !Number.isFinite(payload[key]))) {
      state.learningActionError = "Revisa los campos numéricos del formulario de aprendizaje.";
      if (state.view === "learning") renderLearning(true);
      showToast(state.learningActionError);
      return;
    }
    state.learningLaunching = true;
    state.learningActionError = "";
    if (state.view === "learning") renderLearning(true);
    try {
      const response = await apiFetch("/api/learning/start", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      state.learningLaunching = false;
      showToast("Aprendizaje lanzado en segundo plano");
      state.learningLastFetch = 0;
      await fetchLearning(true);
    } catch (error) {
      state.learningLaunching = false;
      state.learningActionError = error instanceof Error && error.message ? error.message : "No se pudo lanzar el aprendizaje.";
      if (state.view === "learning") renderLearning(true);
      showToast(state.learningActionError);
    }
  }

  async function stopLearning() {
    if (state.learningStopping) return;
    const ok = window.confirm("¿Detener la ejecución de aprendizaje en curso?\n\nSe enviará una señal de parada al proceso y sus instancias de papel. El histórico quedará como detenido.");
    if (!ok) return;
    state.learningStopping = true;
    state.learningActionError = "";
    if (state.view === "learning") renderLearning(true);
    try {
      const response = await apiFetch("/api/learning/stop", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      state.learningStopping = false;
      showToast("Aprendizaje detenido");
      state.learningLastFetch = 0;
      await fetchLearning(true);
    } catch (error) {
      state.learningStopping = false;
      state.learningActionError = error instanceof Error && error.message ? error.message : "No se pudo detener el aprendizaje.";
      if (state.view === "learning") renderLearning(true);
      showToast(state.learningActionError);
    }
  }

  async function deleteLearningRun(runId) {
    if (!runId || state.learningDeleting) return;
    const ok = window.confirm(`¿Borrar la ejecución ${runId}?\n\nSe eliminarán su carpeta y su log. Esta acción no se puede deshacer.`);
    if (!ok) return;
    state.learningDeleting = true;
    state.learningActionError = "";
    if (state.view === "learning") renderLearning(true);
    try {
      const response = await apiFetch("/api/learning/delete", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ run_id: runId }),
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      state.learningDeleting = false;
      if (state.learning && Array.isArray(state.learning.runs)) {
        state.learning.runs = state.learning.runs.filter((run) => run.id !== runId);
      }
      if (state.learningRunId === runId) state.learningRunId = null;
      for (const key of [...state.expandedLearning]) {
        if (key.startsWith(`${runId}|`)) state.expandedLearning.delete(key);
      }
      for (const key of [...state.expandedLearningGens]) {
        if (key.startsWith(`${runId}|`)) state.expandedLearningGens.delete(key);
      }
      showToast("Ejecución borrada");
      state.learningLastFetch = 0;
      await fetchLearning(true);
    } catch (error) {
      state.learningDeleting = false;
      state.learningActionError = error instanceof Error && error.message ? error.message : "No se pudo borrar la ejecución.";
      if (state.view === "learning") renderLearning(true);
      showToast(state.learningActionError);
    }
  }

  async function deletePreviousLearning() {
    if (state.learningDeleting) return;
    const runs = state.learning && Array.isArray(state.learning.runs) ? state.learning.runs : [];
    if (runs.length <= 1) return;
    const keep = runs[0].id;
    const ok = window.confirm(`¿Eliminar todas las ejecuciones anteriores?\n\nSe conservará la más reciente (${keep}) y las que estén en curso. Se borrarán ${runs.length - 1} ejecución(es) y sus logs. Esta acción no se puede deshacer.`);
    if (!ok) return;
    state.learningDeleting = true;
    state.learningActionError = "";
    if (state.view === "learning") renderLearning(true);
    try {
      const response = await apiFetch("/api/learning/delete-previous", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      const text = await response.text();
      if (!response.ok) throw new Error(text.trim() || `HTTP ${response.status}`);
      const result = text ? JSON.parse(text) : {};
      const deleted = Array.isArray(result.deleted) ? result.deleted : [];
      const skipped = Array.isArray(result.skipped) ? result.skipped : [];
      state.learningDeleting = false;
      for (const runId of deleted) {
        if (state.learningRunId === runId) state.learningRunId = null;
        for (const key of [...state.expandedLearning]) {
          if (key.startsWith(`${runId}|`)) state.expandedLearning.delete(key);
        }
        for (const key of [...state.expandedLearningGens]) {
          if (key.startsWith(`${runId}|`)) state.expandedLearningGens.delete(key);
        }
      }
      showToast(skipped.length ? `Eliminadas ${deleted.length}; ${skipped.length} en curso se conservan` : `Ejecuciones anteriores eliminadas: ${deleted.length}`);
      state.learningLastFetch = 0;
      await fetchLearning(true);
    } catch (error) {
      state.learningDeleting = false;
      state.learningActionError = error instanceof Error && error.message ? error.message : "No se pudieron eliminar las ejecuciones anteriores.";
      if (state.view === "learning") renderLearning(true);
      showToast(state.learningActionError);
    }
  }

  function renderLearning(force = false) {
    const container = $("#learning-content");
    if (!container) return;
    const active = document.activeElement;
    if (!force && active && container.contains(active) && active.matches("input, select, textarea")) return;
    if (!state.learning && state.learningError) {
      container.innerHTML = `<article class="card learning-empty">${emptyState("No se pudieron cargar los resultados", state.learningError, "activity")}</article>`;
      return;
    }
    if (!state.learning) {
      container.innerHTML = `<article class="card learning-empty">${emptyState("Cargando resultados del aprendizaje…", "Leyendo la carpeta learning/ del proyecto.", "activity")}</article>`;
      return;
    }
    const runs = Array.isArray(state.learning.runs) ? state.learning.runs : [];
    const launcherHtml = learningLauncherHtml();
    if (!runs.length) {
      const dir = state.learning.learning_dir || "learning";
      container.innerHTML = `${launcherHtml}<article class="card learning-empty">${emptyState("Todavía no hay ejecuciones de aprendizaje", `Configura y lanza una generación arriba, o ejecuta python3 scripts/learning.py --hours 8 --instances 4 --generation-hours 2. Los resultados aparecerán en ${dir}.`, "activity")}</article>`;
      return;
    }
    const selected = selectedLearningRun();
    if (selected && state.learningRunId !== selected.id) state.learningRunId = selected.id;
    const job = state.learning.job || null;
    const run = selected.run || {};
    const quote = run.quote || "USDC";
    const statusInfo = learningStatusLabel(run.status);
    const generations = Array.isArray(selected.generations) ? selected.generations : [];
    const totalCandidates = generations.reduce((sum, g) => sum + (Array.isArray(g.candidates) ? g.candidates.length : 0), 0);
    const planned = Math.max(1, Math.floor((Number(run.hours) || 0) / (Number(run.generation_hours) || 1)));
    const completed = isNum(run.generations_completed) ? run.generations_completed : generations.length;
    const best = selected.best && typeof selected.best === "object" ? selected.best : null;
    const bestConfig = selected.best_config && typeof selected.best_config === "object" ? selected.best_config : null;
    const minTrades = isNum(run.min_trades) ? run.min_trades : 1;
    const bestTradesRaw = best && isNum(best.trades) ? best.trades : 0;
    const bestValid = !!best && best.valid !== false && bestTradesRaw >= minTrades;
    const bestForDisplay = bestValid ? best : null;
    const bestTrades = bestForDisplay && isNum(bestForDisplay.trades) ? bestForDisplay.trades : 0;
    const bestWins = bestForDisplay && isNum(bestForDisplay.wins)
      ? bestForDisplay.wins
      : Math.round((bestTrades * (Number(bestForDisplay && bestForDisplay.win_rate_pct) || 0)) / 100);
    const bestPf = bestForDisplay ? fmtProfitFactor(bestForDisplay.profit_factor, bestWins) : "—";
    const bestValidation = bestForDisplay && bestForDisplay.validation && typeof bestForDisplay.validation === "object" ? bestForDisplay.validation : null;
    const bestPromoted = !!(bestForDisplay && bestForDisplay.promoted && bestValidation && bestValidation.status === "passed");
    const bestTag = bestPromoted
      ? "Validado · promoción manual"
      : (bestValidation ? "No promocionar" : (run.validation_status === "skipped" ? "Validación no realizada" : "Pendiente de validación"));
    const runOptions = runs.map((r) => {
      const meta = r.run || {};
      const [label] = learningStatusLabel(meta.status);
      const started = meta.started_at ? fmtShortDate(meta.started_at) : "—";
      return `<option value="${esc(r.id)}" ${r.id === selected.id ? "selected" : ""}>${esc(r.id)} · ${esc(label)} · ${esc(started)}</option>`;
    }).join("");
    const kpis = [
      ["Generaciones", `${completed} / ${planned}`, "activity", "", `${fmtNum(run.hours, 1, 1)} h · ventana ${fmtNum(run.generation_hours, 1, 1)} h`],
      ["Candidatos", fmtNum(totalCandidates, 0, 0), "target", "", `${run.instances ?? "—"} por generación · ${quote}`],
      ["Mejor fitness", bestForDisplay ? fmtSigned(bestForDisplay.fitness, 2) : "—", "trendUp", bestForDisplay && bestForDisplay.fitness > 0 ? "green" : bestForDisplay && bestForDisplay.fitness < 0 ? "red" : "", bestForDisplay ? bestForDisplay.id : (best ? "Sin muestra suficiente" : "Aún sin candidatos evaluados")],
      ["Mejor retorno", bestForDisplay ? fmtPct(bestForDisplay.return_pct, 2, true) : "—", "wallet", bestForDisplay && bestForDisplay.return_pct > 0 ? "green" : bestForDisplay && bestForDisplay.return_pct < 0 ? "red" : "", bestForDisplay ? `DD ${fmtPct(bestForDisplay.max_drawdown_pct, 2, false)} · PF ${bestPf}` : "—"],
    ];
    const kpiHtml = kpis.map(([label, value, icon, cls, sub]) => `
      <article class="card kpi-card">
        <div class="kpi-top"><span class="kpi-label">${esc(label)}</span><span class="kpi-icon ${cls}">${ICONS[icon] || ICONS.activity}</span></div>
        <div class="kpi-value">${esc(value)}</div>
        <div class="kpi-sub">${esc(sub)}</div>
      </article>`).join("");
    const validationRows = bestValidation ? [
      ["Validación", learningValidationLabel(bestValidation.status)],
      ["Retorno validación", bestValidation.best ? fmtPct(bestValidation.best.return_pct, 2, true) : "—"],
      ["Retorno control", bestValidation.control ? fmtPct(bestValidation.control.return_pct, 2, true) : "—"],
      ["Trades validación", bestValidation.best ? `${fmtNum(bestValidation.best.trades, 0, 0)} / control ${fmtNum(bestValidation.control && bestValidation.control.trades, 0, 0)}` : "—"],
      ["Promocionable", bestPromoted ? "Sí" : "No"],
    ] : [];
    const bestRows = bestForDisplay ? [
      ["Candidato", bestForDisplay.id || "—"],
      ["Generación", String(bestForDisplay.generation ?? "—")],
      ["Fitness", fmtSigned(bestForDisplay.fitness, 2)],
      ["Retorno", fmtPct(bestForDisplay.return_pct, 2, true)],
      ["Drawdown máximo", fmtPct(bestForDisplay.max_drawdown_pct, 2, false)],
      ["Profit factor", bestPf],
      ["Trades cerrados", fmtNum(bestForDisplay.trades, 0, 0)],
      ["Tasa de acierto", `${fmtNum(bestForDisplay.win_rate_pct, 1, 1)} %`],
      ["Comisiones", `${fmtNum(bestForDisplay.fees_quote, 4, 4)} ${quote}`],
      ["Pausa automática", bestForDisplay.auto_pause_reason || "No"],
      ["Actualizado", bestForDisplay.updated_at ? fmtShortDate(bestForDisplay.updated_at) : "—"],
      ...(bestValidation ? validationRows : [["Validación", run.validation_status === "skipped" ? "No realizada" : "Pendiente"]]),
    ] : [];
    const bestHtml = bestForDisplay ? `
      <article class="card">
        <div class="card-head">
          <div>
            <div class="eyebrow">Mejor candidato</div>
            <h2>${esc(bestForDisplay.id || "—")}</h2>
          </div>
          <span class="tag ${bestPromoted ? "accent" : "warn"}">${esc(bestTag)}</span>
        </div>
        <div class="session-list">
          ${bestRows.map(([label, value]) => `<div class="session-row"><span class="label">${esc(label)}</span><span class="value">${esc(value)}</span></div>`).join("")}
        </div>
        <p class="learning-hint">${bestPromoted && bestConfig ? `Configuración guardada en <code>${esc(state.learning.learning_dir || "learning")}/${esc(selected.id)}/best-config.json</code>. Para aplicarla, cópiala a <code>state/paper/config.json</code> o introdúcela en Configuración.` : esc(bestForDisplay.note || "No hay configuración promocionable.")}</p>
      </article>
      ${bestPromoted && bestConfig ? `<article class="card">
        <div class="card-head">
          <div>
            <div class="eyebrow">Configuración resultante</div>
            <h2>Parámetros del mejor candidato</h2>
          </div>
        </div>
        <div class="learning-config-grid">
          ${learningConfigEntries(bestConfig, quote).map(([label, value]) => `<div class="learning-config-item"><span>${esc(label)}</span><strong>${esc(value)}</strong></div>`).join("")}
        </div>
      </article>` : ""}` : `
      <article class="card">
        <div class="card-head"><div><div class="eyebrow">Mejor candidato</div><h2>${best ? "Sin muestra suficiente" : "Aún sin resultados"}</h2></div></div>
        <p class="learning-hint">${best ? "Ningún candidato llegó al mínimo de operaciones cerradas. No se destaca ninguna configuración ni se genera best-config.json." : "Cuando termine la primera ventana se elegirá el candidato con mejor fitness y aparecerá aquí."}</p>
      </article>`;
    const genHtml = generations.length ? generations.map((gen) => {
      const candidates = Array.isArray(gen.candidates) ? gen.candidates : [];
      const genKey = `${selected.id}|${gen.generation}`;
      const genOpen = state.expandedLearningGens.has(genKey);
      const validBest = candidates.find((cand) => cand.id === gen.best_id && cand.valid !== false && (Number(cand.trades) || 0) >= minTrades);
      const genBestLabel = validBest ? validBest.id : (candidates.length ? "sin muestra" : "—");
      let tableHtml = "";
      if (genOpen) {
        const rows = [];
        for (const cand of candidates) {
          const key = `${selected.id}|${gen.generation}|${cand.id}`;
          const open = state.expandedLearning.has(key);
          const [statusText, statusCls] = learningCandStatus(cand, minTrades);
          const candTrades = Number(cand.trades) || 0;
          const candValid = cand.valid !== false && candTrades >= minTrades;
          const wins = isNum(cand.wins) ? cand.wins : Math.round((candTrades * (Number(cand.win_rate_pct) || 0)) / 100);
          const isBest = !!gen.best_id && cand.id === gen.best_id && candValid;
          const label = cand.label || "—";
          const parents = Array.isArray(cand.parents) && cand.parents.length ? cand.parents.join(" × ") : "";
          const origin = parents ? `${label} ← ${parents}` : label;
          rows.push(`
            <tr class="expandable ${open ? "open" : ""} ${isBest ? "best-row" : ""}" data-learning-key="${esc(key)}" tabindex="0" aria-expanded="${open}">
              <td><div class="cand-id"><span class="coin-badge">${esc(String(cand.index ?? 0).padStart(2, "0"))}</span><div><strong>${esc(cand.id)}</strong><small title="${esc(origin)}">${esc(origin)}</small></div></div></td>
              <td class="num mono ${pnlClass(cand.fitness)}">${esc(fmtSigned(cand.fitness, 2))}</td>
              <td class="num mono ${pnlClass(cand.return_pct)}">${esc(fmtPct(cand.return_pct, 2, true))}</td>
              <td class="num mono">${esc(fmtPct(cand.max_drawdown_pct, 2, false))}</td>
              <td class="num mono">${esc(fmtProfitFactor(cand.profit_factor, wins))}</td>
              <td class="num mono">${fmtNum(cand.trades, 0, 0)}</td>
              <td class="num mono">${esc(fmtPct(cand.win_rate_pct, 1, false))}</td>
              <td class="num mono">${fmtNum(cand.fees_quote, 4, 4)}</td>
              <td>${cand.auto_pause_reason ? statusTag(String(cand.auto_pause_reason).slice(0, 28), "warn") : '<span class="muted">—</span>'}</td>
              <td>${statusTag(statusText, statusCls)}${cand.errors > 0 ? ` <span class="tag down">${fmtNum(cand.errors, 0, 0)} err</span>` : ""}</td>
            </tr>`);
          if (open) {
            const entries = learningConfigEntries(cand.config, quote);
            rows.push(`
              <tr class="detail-row"><td colspan="10">
                <div class="detail-box">
                  <div class="detail-section">
                    <h4>Configuración del candidato</h4>
                    <div class="learning-config-grid">
                      ${entries.map(([label2, value]) => `<div class="learning-config-item"><span>${esc(label2)}</span><strong>${esc(value)}</strong></div>`).join("")}
                    </div>
                  </div>
                </div>
              </td></tr>`);
          }
        }
        tableHtml = `
          <div class="table-scroll">
            <table class="data-table learning-table">
              <thead><tr>
                <th>Candidato</th>
                <th class="num">Fitness</th>
                <th class="num">Retorno</th>
                <th class="num">DD máx</th>
                <th class="num">PF</th>
                <th class="num">Trades</th>
                <th class="num">Acierto</th>
                <th class="num">Comisiones</th>
                <th>Pausa auto</th>
                <th>Estado</th>
              </tr></thead>
              <tbody>${rows.join("")}</tbody>
            </table>
          </div>`;
      }
      return `
        <article class="card table-card learning-gen ${genOpen ? "open" : ""}">
          <div class="card-head learning-gen-head">
            <button type="button" class="learning-gen-toggle" data-learning-gen="${esc(genKey)}" aria-expanded="${genOpen}">
              <span class="learning-gen-chevron" aria-hidden="true">${genOpen ? "▾" : "▸"}</span>
              <span class="learning-gen-summary">
                <span class="eyebrow">Generación ${esc(String(gen.generation))}${gen.ts ? ` · ${esc(fmtShortDate(gen.ts))}` : ""}</span>
                <strong>${candidates.length} ${candidates.length === 1 ? "candidato" : "candidatos"}</strong>
                <span class="card-sub">Ventana ${esc(fmtDuration(gen.window_seconds))} · mejor: ${esc(genBestLabel)}</span>
              </span>
            </button>
            <span class="tag neutral">${genOpen ? "Pulsa para plegar" : "Pulsa para ver candidatos"}</span>
          </div>
          ${tableHtml}
        </article>`;
    }).join("") : `<article class="card learning-empty">${emptyState("La primera generación sigue en curso", "Cuando termine la ventana aparecerán aquí las métricas de cada candidato.", "activity")}</article>`;

    container.innerHTML = `
      ${launcherHtml}
      <article class="card learning-toolbar-card">
        <div class="learning-toolbar">
          <div>
            <div class="eyebrow">Ejecuciones guardadas</div>
            <h2>Monitor de aprendizaje</h2>
            <p class="card-sub">Resultados de instancias en papel. La ejecución más reciente aparece primero; elige otra para comparar.</p>
          </div>
          <div class="learning-toolbar-actions">
            <label class="learning-run-picker">
              <span class="k">Ejecución</span>
              <select id="learning-run-select" aria-label="Elegir ejecución de aprendizaje">${runOptions}</select>
            </label>
            <div class="learning-run-actions">
              <button type="button" class="btn ghost danger-btn" data-learning-delete-selected ${state.learningDeleting || (job && job.status === "running" && job.run_id === selected.id) ? "disabled" : ""} title="Borrar la ejecución seleccionada y su log">${state.learningDeleting ? "Borrando…" : "Borrar esta"}</button>
              ${runs.length > 1 ? `<button type="button" class="btn ghost danger-btn" data-learning-delete-previous ${state.learningDeleting ? "disabled" : ""} title="Borrar todas las ejecuciones anteriores y conservar la más reciente">Eliminar anteriores</button>` : ""}
            </div>
          </div>
        </div>
      </article>
      <div class="learning-run-meta">
        <span class="tag ${statusInfo[1]}">${esc(statusInfo[0])}</span>
        <span class="tag neutral">${esc(quote)}</span>
        <span class="tag neutral">${run.instances ?? "—"} instancias</span>
        <span class="tag neutral">mín. ${esc(String(run.min_trades ?? "—"))} trades</span>
        ${run.validation_status ? `<span class="tag ${run.promoted ? "up" : "warn"}">Validación: ${esc(learningValidationLabel(run.validation_status))}</span>` : ""}
        <span class="muted">Inicio ${esc(fmtDateTime(run.started_at))}${run.finished_at ? ` · fin ${esc(fmtDateTime(run.finished_at))}` : ""}</span>
      </div>
      <div class="kpi-grid">${kpiHtml}</div>
      <div class="learning-best-grid">${bestHtml}</div>
      <div class="section-head">
        <div>
          <h2>Generaciones</h2>
          <p>Cada generación es una ventana de papel; los candidatos se ordenan por fitness.</p>
        </div>
        <div class="learning-gens-actions">
          <span class="muted">${generations.length} ${generations.length === 1 ? "generación" : "generaciones"} · ${totalCandidates} candidatos</span>
          ${generations.length ? `<button type="button" class="btn ghost btn-small" data-learning-gens-expand>Expandir todas</button>
          <button type="button" class="btn ghost btn-small" data-learning-gens-collapse>Colapsar todas</button>` : ""}
        </div>
      </div>
      ${genHtml}
    `;
  }
  async function fetchLearning(force = false) {
    if (state.learningFetching) return;
    if (!force && Date.now() - state.learningLastFetch < 5000) return;
    state.learningFetching = true;
    try {
      const response = await apiFetch("/api/learning", { cache: "no-store" });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data = await response.json();
      state.learning = data;
      state.learningError = "";
      state.learningLastFetch = Date.now();
      const runs = Array.isArray(data.runs) ? data.runs : [];
      if (!state.learningRunId || !runs.some((r) => r.id === state.learningRunId)) {
        state.learningRunId = runs.length ? runs[0].id : null;
      }
      if (state.view === "learning") {
        const container = $("#learning-content");
        const active = document.activeElement;
        const editing = container && active && container.contains(active) && active.matches("input, select, textarea");
        if (!editing) renderLearning();
      }
    } catch (error) {
      console.error("No se pudo consultar /api/learning:", error);
      state.learningError = error instanceof Error && error.message ? error.message : "No se pudieron cargar los resultados.";
      if (state.view === "learning") renderLearning();
    } finally {
      state.learningFetching = false;
    }
  }

  // ---------- Fetch + ciclo de vida ----------
  async function fetchData(manual = false) {
    if (state.isFetching) return;
    state.isFetching = true;
    const refreshBtn = $("#refresh-btn");
    if (manual) refreshBtn.classList.add("spinning");
    let data = null;
    try {
      const response = await apiFetch("/api/dashboard", { cache: "no-store" });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      data = await response.json();
    } catch (error) {
      console.error("No se pudo consultar /api/dashboard:", error);
      state.offline = true;
      if (state.data) renderChrome();
      else renderConnectionStatus();
      if (manual) showToast("No se pudo conectar con el bot");
      return;
    } finally {
      state.isFetching = false;
      if (manual) refreshBtn.classList.remove("spinning");
    }
    state.data = data;
    state.lastFetch = Date.now();
    state.offline = false;
    state.activeQuote = (data.wallet && data.wallet.quote_asset) || (data.bot && data.bot.quote_asset) || "USDC";
    for (const symbol of [...state.closingPositions]) {
      if (!data.positions.some((p) => p.symbol === symbol)) state.closingPositions.delete(symbol);
    }
    if (manual) showToast("Datos actualizados");
    try {
      renderChrome();
      renderLiveSettings();
      renderActiveView();
      updateScanCounters();
      if (state.view === "learning") fetchLearning(manual);
      if (state.view === "config") {
        fetchMarkets(manual);
        fetchPaper();
        fetchExchanges();
      }
    } catch (error) {
      console.error("Error al dibujar el dashboard:", error);
    }
  }

  function switchView(view) {
    if (!VIEW_META[view]) return;
    state.view = view;
    renderChrome();
    renderActiveView();
    if (view === "learning") fetchLearning(true);
    if (view === "config") setConfigTab(state.configTab);
    window.scrollTo({ top: 0, behavior: "auto" });
  }

  function initEvents() {
    $$(".nav-item").forEach((btn) => {
      btn.addEventListener("click", () => switchView(btn.dataset.view));
    });
    $$("[data-view-link]").forEach((el) => {
      el.addEventListener("click", (event) => {
        event.preventDefault();
        switchView(el.dataset.viewLink);
      });
    });
    document.addEventListener("click", (event) => {
      const closeBtn = event.target.closest("[data-close-position]");
      if (closeBtn) {
        closePosition(closeBtn.dataset.closePosition);
        return;
      }
      const target = event.target.closest("[data-goto]");
      if (target) switchView(target.dataset.goto);
    });

    const pauseBtn = $("#pause-btn");
    if (pauseBtn) pauseBtn.addEventListener("click", togglePause);

    $("#refresh-btn").addEventListener("click", () => fetchData(true));
    $("#theme-btn").addEventListener("click", toggleTheme);

    $("#export-btn").addEventListener("click", exportSnapshot);
    $("#export-trades").addEventListener("click", exportTradesCsv);

    $("#chart-range").addEventListener("click", (event) => {
      const btn = event.target.closest("button[data-range]");
      if (!btn) return;
      state.chartRange = btn.dataset.range;
      $$("#chart-range button").forEach((b) => b.classList.toggle("active", b === btn));
      if (state.data) renderEquityChart(state.data);
    });

    $("#market-body").addEventListener("click", (event) => {
      const row = event.target.closest("tr.expandable");
      if (!row) return;
      const symbol = row.dataset.symbol;
      if (state.expandedMarkets.has(symbol)) state.expandedMarkets.delete(symbol);
      else state.expandedMarkets.add(symbol);
      if (state.data) renderMarket();
    });
    $("#market-body").addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const row = event.target.closest("tr.expandable");
      if (!row) return;
      event.preventDefault();
      row.click();
    });

    $("#trades-body").addEventListener("click", (event) => {
      const row = event.target.closest("tr.expandable");
      if (!row) return;
      const id = row.dataset.trade;
      if (state.expandedTrades.has(id)) state.expandedTrades.delete(id);
      else state.expandedTrades.add(id);
      if (state.data) renderTrades();
    });
    $("#trades-body").addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const row = event.target.closest("tr.expandable");
      if (!row) return;
      event.preventDefault();
      row.click();
    });

    $("#event-level-filter").addEventListener("click", (event) => {
      const btn = event.target.closest("button[data-level]");
      if (!btn) return;
      state.eventsLevel = btn.dataset.level;
      $$("#event-level-filter button").forEach((b) => b.classList.toggle("active", b === btn));
      if (state.data) renderEvents();
    });
    $("#event-range-filter").addEventListener("click", (event) => {
      const btn = event.target.closest("button[data-range]");
      if (!btn) return;
      state.eventsRange = btn.dataset.range;
      $$("#event-range-filter button").forEach((b) => b.classList.toggle("active", b === btn));
      if (state.data) renderEvents();
    });
    $("#event-agent").addEventListener("change", (event) => {
      state.eventsAgent = event.target.value;
      if (state.data) renderEvents();
    });
    $("#event-search").addEventListener("input", (event) => {
      state.eventsSearch = event.target.value;
      if (state.data) renderEvents();
    });
    $("#events-list").addEventListener("click", (event) => {
      const row = event.target.closest(".event-summary-row");
      if (!row) return;
      const item = row.closest(".event-item");
      if (!item) return;
      const key = item.dataset.key;
      if (state.expandedEvents.has(key)) state.expandedEvents.delete(key);
      else state.expandedEvents.add(key);
      item.classList.toggle("open");
      row.setAttribute("aria-expanded", item.classList.contains("open") ? "true" : "false");
    });
    $("#events-list").addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const row = event.target.closest(".event-summary-row");
      if (!row) return;
      event.preventDefault();
      row.click();
    });

    const marketsEditor = $("#markets-editor");
    if (marketsEditor) {
      marketsEditor.addEventListener("change", (event) => {
        const target = event.target;
        if (!target.matches || !target.matches("input[type='checkbox']")) return;
        const group = target.closest("[data-market-group]");
        if (!group) return;
        if (target.matches("[data-market-all]")) {
          const checked = target.checked;
          $$("[data-market-base]", group).forEach((box) => {
            box.checked = checked;
            box.disabled = checked;
          });
        } else if (target.matches("[data-market-base]")) {
          const master = $("[data-market-all]", group);
          const boxes = $$("[data-market-base]", group);
          const allChecked = boxes.length > 0 && boxes.every((box) => box.checked);
          if (master) master.checked = allChecked;
          boxes.forEach((box) => { box.disabled = allChecked; });
        }
        updateMarketGroupCount(group);
        state.marketsDirty = true;
        state.marketsError = "";
        updateMarketsBar();
      });
      marketsEditor.addEventListener("click", (event) => {
        const selectAll = event.target.closest("[data-market-select-all]");
        const selectNone = event.target.closest("[data-market-select-none]");
        if (selectAll || selectNone) {
          const group = (selectAll || selectNone).closest("[data-market-group]");
          if (!group) return;
          const checked = Boolean(selectAll);
          const master = $("[data-market-all]", group);
          if (master) master.checked = checked;
          $$("[data-market-base]", group).forEach((box) => {
            box.checked = checked;
            box.disabled = checked;
          });
          updateMarketGroupCount(group);
          state.marketsDirty = true;
          state.marketsError = "";
          updateMarketsBar();
          return;
        }
        if (event.target.closest("#markets-reset")) {
          if (!state.marketsSaving) resetMarketsToDefaults();
          return;
        }
        if (event.target.closest("#markets-save")) {
          if (!state.marketsSaving && state.marketsDirty) saveMarkets();
          return;
        }
        if (event.target.closest("#markets-discard")) {
          if (state.marketsSaving || !state.marketsDirty) return;
          state.marketsDirty = false;
          state.marketsError = "";
          renderMarketsEditor(true);
          showToast("Cambios de mercados descartados");
        }
      });
    }

    const viewConfig = $("#view-config");
    if (viewConfig) {
      viewConfig.addEventListener("input", (event) => {
        if (event.target.matches("[data-config-field]")) syncConfigDraftFromForm();
      });
      viewConfig.addEventListener("change", (event) => {
        if (event.target.matches("[data-config-field]")) syncConfigDraftFromForm();
      });
      viewConfig.addEventListener("click", (event) => {
        const tabBtn = event.target.closest("[data-config-tab]");
        if (tabBtn) {
          setConfigTab(tabBtn.dataset.configTab);
          return;
        }
        const presetBtn = event.target.closest("[data-config-preset]");
        if (presetBtn) {
          if (presetBtn.disabled || state.configSaving) return;
          const label = presetBtn.textContent.trim();
          applyConfigRequest({ preset: presetBtn.dataset.configPreset }, `Perfil aplicado: ${label}`);
          return;
        }
        if (event.target.closest("[data-config-save]")) {
          if (state.configSaving) return;
          const parsed = configPayloadFromForm();
          if (parsed.error) {
            state.configError = parsed.error;
            updateConfigBar();
            showToast(parsed.error);
            return;
          }
          applyConfigRequest({ values: parsed.values }, "Configuración guardada");
          return;
        }
        if (event.target.closest("[data-config-discard]")) {
          if (state.configSaving || !state.configDirty) return;
          state.configDraft = null;
          state.configDirty = false;
          state.configError = "";
          renderConfig(true);
          showToast("Cambios descartados");
          return;
        }
        const exchangeBtn = event.target.closest("[data-exchange-select]");
        if (exchangeBtn) {
          if (!exchangeBtn.disabled) selectExchange(exchangeBtn.dataset.exchangeSelect);
          return;
        }
        if (event.target.closest("[data-paper-save]")) {
          if (!state.paperBusy) savePaperSettings();
          return;
        }
        if (event.target.closest("[data-paper-reset]")) {
          if (!state.paperBusy) resetPaperAccount();
          return;
        }
        if (event.target.closest("[data-paper-clear]")) {
          if (!state.paperBusy) clearPaperHistory();
          return;
        }
      });
    }

    const liveContainer = $("#live-config");
    const markLiveDirty = (event) => {
      if (!event.target.matches || !event.target.matches("[data-live-field], input[name='live-mode']")) return;
      state.liveDirty = true;
      state.liveError = "";
      updateLiveBar();
    };
    liveContainer.addEventListener("input", markLiveDirty);
    liveContainer.addEventListener("change", markLiveDirty);
    liveContainer.addEventListener("click", (event) => {
      if (event.target.closest("[data-live-save]")) {
        if (!state.liveSaving && state.liveDirty) saveLiveSettings();
        return;
      }
      if (event.target.closest("[data-live-discard]")) {
        if (state.liveSaving || !state.liveDirty) return;
        state.liveDirty = false;
        state.liveError = "";
        renderLiveSettings(true);
        showToast("Cambios de uso real descartados");
      }
    });

    const learningContent = $("#learning-content");
    learningContent.addEventListener("input", (event) => {
      if (event.target.matches("[data-learning-field]")) {
        state.learningForm[event.target.dataset.learningField] = event.target.value;
        state.learningActionError = "";
      }
    });
    learningContent.addEventListener("change", (event) => {
      if (event.target.matches("[data-learning-field]")) {
        state.learningForm[event.target.dataset.learningField] = event.target.value;
        state.learningActionError = "";
        return;
      }
      if (event.target.matches("#learning-run-select")) {
        state.learningRunId = event.target.value;
        renderLearning(true);
      }
    });
    learningContent.addEventListener("toggle", (event) => {
      if (event.target.matches && event.target.matches("details.learning-advanced")) {
        state.learningAdvancedOpen = event.target.open;
      }
    }, true);
    learningContent.addEventListener("click", (event) => {
      if (event.target.closest("[data-learning-start]")) {
        if (!state.learningLaunching) startLearning();
        return;
      }
      if (event.target.closest("[data-learning-stop]")) {
        if (!state.learningStopping) stopLearning();
        return;
      }
      if (event.target.closest("[data-learning-delete-selected]")) {
        const selected = selectedLearningRun();
        if (selected) deleteLearningRun(selected.id);
        return;
      }
      if (event.target.closest("[data-learning-delete-previous]")) {
        deletePreviousLearning();
        return;
      }
      if (event.target.closest("[data-learning-gens-expand]")) {
        const selected = selectedLearningRun();
        if (selected) {
          for (const gen of (Array.isArray(selected.generations) ? selected.generations : [])) {
            state.expandedLearningGens.add(`${selected.id}|${gen.generation}`);
          }
          renderLearning(true);
        }
        return;
      }
      if (event.target.closest("[data-learning-gens-collapse]")) {
        const selected = selectedLearningRun();
        if (selected) {
          for (const key of [...state.expandedLearningGens]) {
            if (key.startsWith(`${selected.id}|`)) state.expandedLearningGens.delete(key);
          }
          renderLearning(true);
        }
        return;
      }
      const genBtn = event.target.closest("[data-learning-gen]");
      if (genBtn) {
        const key = genBtn.dataset.learningGen;
        if (state.expandedLearningGens.has(key)) state.expandedLearningGens.delete(key);
        else state.expandedLearningGens.add(key);
        renderLearning(true);
        return;
      }
      const row = event.target.closest("tr.expandable[data-learning-key]");
      if (!row) return;
      const key = row.dataset.learningKey;
      if (state.expandedLearning.has(key)) state.expandedLearning.delete(key);
      else state.expandedLearning.add(key);
      renderLearning(true);
    });
    learningContent.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const row = event.target.closest("tr.expandable[data-learning-key]");
      if (!row) return;
      event.preventDefault();
      row.click();
    });

    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) fetchData();
    });
  }

  function start() {
    initTheme();
    initEvents();
    fetchData();
    setInterval(() => {
      if (!document.hidden) fetchData();
    }, 4000);
    setInterval(() => {
      updateAgo();
      updateScanCounters();
    }, 1000);
    setInterval(() => {
      if (document.hidden) return;
      if (state.view === "learning") fetchLearning();
      if (state.view === "config") {
        if (state.configTab === "paper") fetchPaper();
        if (state.configTab === "exchanges") fetchExchanges();
      }
    }, 3000);
  }

  start();
})();
