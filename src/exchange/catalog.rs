use serde::Serialize;

/// Ficha de un exchange. Datos de referencia revisados en diciembre de 2026;
/// las comisiones y límites pueden cambiar, por eso cada ficha enlaza a la fuente oficial.
#[derive(Debug, Clone, Serialize)]
pub struct ExchangeProfile {
    pub id: &'static str,
    pub name: &'static str,
    pub country: &'static str,
    pub founded: u16,
    pub regulated: &'static str,
    pub eu_available: bool,
    pub maker_pct: f64,
    pub taker_pct: f64,
    pub fee_note: &'static str,
    pub spot_pairs: &'static str,
    pub quotes: &'static [&'static str],
    pub kyc: &'static str,
    pub sepa: &'static str,
    pub testnet: &'static str,
    pub rate_limit: &'static str,
    pub api_public: &'static str,
    pub api_docs: &'static str,
    pub website: &'static str,
    pub signup: &'static str,
    pub status: &'static str,
    pub paper_supported: bool,
    pub live_supported: bool,
    pub tags: &'static [&'static str],
    pub notes: &'static str,
}

pub const BASE_URLS: &[(&str, &str)] = &[
    ("bitvavo", "https://api.bitvavo.com/v2"),
    ("kraken", "https://api.kraken.com/0/public"),
    ("binance", "https://api.binance.com"),
    ("okx", "https://www.okx.com"),
    ("kucoin", "https://api.kucoin.com"),
    ("bybit", "https://api.bybit.com"),
    ("bitstamp", "https://www.bitstamp.net/api/v2"),
];

pub static PROFILES: &[ExchangeProfile] = &[
    ExchangeProfile {
        id: "bitvavo",
        name: "Bitvavo",
        country: "Países Bajos",
        founded: 2018,
        regulated: "AFM (Países Bajos) con licencia MiCA; entidad de pago DNB",
        eu_available: true,
        maker_pct: 0.15,
        taker_pct: 0.25,
        fee_note: "EUR 0,15 % maker / 0,25 % taker (nivel inicial); USDC 0,05 %; baja con volumen 30 d",
        spot_pairs: "400+ monedas (unos 300+ mercados EUR y varios USDC)",
        quotes: &["EUR", "USDC"],
        kyc: "Obligatorio (documento de identidad, selfie y dirección)",
        sepa: "Sí, depósitos y retiros SEPA gratuitos",
        testnet: "No hay testnet pública; este bot ofrece modo papel",
        rate_limit: "1.000 puntos de peso/min; sin clave por IP, bloqueo de 15 min; con clave, 1 min",
        api_public: "https://api.bitvavo.com/v2",
        api_docs: "https://docs.bitvavo.com/",
        website: "https://bitvavo.com/",
        signup: "https://account.bitvavo.com/",
        status: "https://status.bitvavo.com/",
        paper_supported: true,
        live_supported: true,
        tags: &["EUR", "SEPA gratis", "MiCA", "Live disponible"],
        notes: "Único exchange con envío de órdenes reales (modo live) en esta versión. Paper y live usan la API v2.",
    },
    ExchangeProfile {
        id: "kraken",
        name: "Kraken",
        country: "Estados Unidos y Europa (Irlanda)",
        founded: 2011,
        regulated: "Kraken Digital Asset Exchange Europe (Banco Central de Irlanda, MiCA)",
        eu_available: true,
        maker_pct: 0.40,
        taker_pct: 0.80,
        fee_note: "Pro nivel inicial 0,40 % maker / 0,80 % taker; baja fuerte con volumen 30 d",
        spot_pairs: "600+ monedas; ~1.400 pares en la API pública (EUR, USD, USDC, USDT, GBP)",
        quotes: &["EUR", "USD", "USDC", "USDT", "GBP"],
        kyc: "Obligatorio (identidad y dirección)",
        sepa: "Sí, SEPA y SEPA Instant",
        testnet: "No hay demo pública general; paper propio de este bot",
        rate_limit: "Límite por contador de llamadas: ~20 req/s por IP en API pública; castigo temporal si se supera",
        api_public: "https://api.kraken.com/0/public",
        api_docs: "https://docs.kraken.com/api/",
        website: "https://www.kraken.com/",
        signup: "https://www.kraken.com/sign-up",
        status: "https://status.kraken.com/",
        paper_supported: true,
        live_supported: false,
        tags: &["EUR", "SEPA", "MiCA", "Histórico"],
        notes: "Los símbolos internos BASE-QUOTE se traducen a los pares nativos (XBT/EUR, etc.). Intervalos de velas: 1m, 5m, 15m, 30m, 1h, 4h y 1d.",
    },
    ExchangeProfile {
        id: "binance",
        name: "Binance",
        country: "Global (varias entidades locales)",
        founded: 2017,
        regulated: "Regulación variable por país; entidades europeas con licencias locales/MiCA",
        eu_available: true,
        maker_pct: 0.10,
        taker_pct: 0.10,
        fee_note: "Spot 0,10 % maker / 0,10 % taker; 25 % de descuento pagando con BNB (0,075 %)",
        spot_pairs: "350+ monedas; miles de pares (USDT, USDC, EUR, BTC, BNB)",
        quotes: &["USDT", "USDC", "EUR", "BTC", "BNB"],
        kyc: "Obligatorio para depositar, operar y retirar",
        sepa: "Sí en varias entidades europeas; revisa tu país y los límites locales",
        testnet: "Sí, Spot Testnet para API",
        rate_limit: "6.000 puntos de peso/min por IP (spot); 100 órdenes/10 s",
        api_public: "https://api.binance.com",
        api_docs: "https://developers.binance.com/docs/binance-spot-api-docs",
        website: "https://www.binance.com/",
        signup: "https://accounts.binance.com/register",
        status: "https://www.binance.com/en/support/announcement",
        paper_supported: true,
        live_supported: false,
        tags: &["USDT", "Liquidez", "Testnet"],
        notes: "Disponibilidad y cumplimiento varían por región. En este bot solo se usa para mercado público en modo papel.",
    },
    ExchangeProfile {
        id: "okx",
        name: "OKX",
        country: "Global y Europa (Malta)",
        founded: 2017,
        regulated: "OKX Europe Ltd. con licencia MiCA de la MFSA (Malta)",
        eu_available: true,
        maker_pct: 0.08,
        taker_pct: 0.10,
        fee_note: "Global 0,08 % / 0,10 %; cuenta spot europea puede aplicar 0,10 % / 0,20 %; revisa tu tarifa",
        spot_pairs: "300+ monedas; ~1.250 pares (USDT, USDC, EUR, BTC)",
        quotes: &["USDT", "USDC", "EUR", "BTC"],
        kyc: "Obligatorio (identidad y dirección)",
        sepa: "Sí en OKX Europa (SEPA y SEPA Instant)",
        testnet: "Sí, demo trading con API simulada",
        rate_limit: "Por endpoint: tickers 20 req/2 s; libro 40 req/2 s; órdenes 60 req/2 s",
        api_public: "https://www.okx.com/api/v5",
        api_docs: "https://www.okx.com/docs-v5/",
        website: "https://www.okx.com/",
        signup: "https://www.okx.com/account/register",
        status: "https://status.okx.com/",
        paper_supported: true,
        live_supported: false,
        tags: &["EUR", "MiCA", "Testnet"],
        notes: "Los pares ya usan el formato BTC-USDT. Intervalos disponibles: 1m a 6h, 12h y 1d (8h no está soportado).",
    },
    ExchangeProfile {
        id: "kucoin",
        name: "KuCoin",
        country: "Seychelles",
        founded: 2017,
        regulated: "Regulación offshore (Seychelles); KYC obligatorio para operar",
        eu_available: true,
        maker_pct: 0.10,
        taker_pct: 0.10,
        fee_note: "Clase A 0,10 % / 0,10 %; otras clases pueden llegar a 0,20 % o 0,30 %",
        spot_pairs: "900+ mercados (USDT, USDC, EUR, BTC)",
        quotes: &["USDT", "USDC", "EUR", "BTC"],
        kyc: "Obligatorio",
        sepa: "No directo; entra por transferencia cripto o proveedores locales",
        testnet: "Sí, sandbox de API",
        rate_limit: "Pool público por IP; ~4.000 peticiones/30 s en VIP0 (varía por endpoint)",
        api_public: "https://api.kucoin.com",
        api_docs: "https://www.kucoin.com/docs/",
        website: "https://www.kucoin.com/",
        signup: "https://www.kucoin.com/ucenter/signup",
        status: "https://status.kucoin.com/",
        paper_supported: true,
        live_supported: false,
        tags: &["USDT", "Muchos pares", "Testnet"],
        notes: "Sin licencia MiCA; valora el riesgo regulatorio antes de usar dinero real. En este bot solo se usa para papel.",
    },
    ExchangeProfile {
        id: "bybit",
        name: "Bybit",
        country: "Dubái (EAU) y Europa (Austria)",
        founded: 2018,
        regulated: "VARA (Dubái); Bybit EU GmbH con licencia MiCA en Austria",
        eu_available: true,
        maker_pct: 0.10,
        taker_pct: 0.10,
        fee_note: "Spot 0,10 % maker / 0,10 % taker; 25 % de descuento con MNT",
        spot_pairs: "~500 pares spot (USDT, USDC, EUR, BTC)",
        quotes: &["USDT", "USDC", "EUR", "BTC"],
        kyc: "Obligatorio",
        sepa: "Sí a través de Bybit EU; revisa comisiones y disponibilidad",
        testnet: "Sí, testnet de API",
        rate_limit: "600 peticiones/5 s por IP en mercado público; 10 órdenes/s",
        api_public: "https://api.bybit.com",
        api_docs: "https://bybit-exchange.github.io/docs/v5/intro",
        website: "https://www.bybit.com/",
        signup: "https://www.bybit.com/register",
        status: "https://status.bybit.com/",
        paper_supported: true,
        live_supported: false,
        tags: &["EUR", "MiCA (UE)", "Testnet"],
        notes: "Fuerte en derivados; este bot solo usa su mercado spot. Intervalos de velas en minutos equivalentes al estándar.",
    },
    ExchangeProfile {
        id: "bitstamp",
        name: "Bitstamp",
        country: "Luxemburgo (grupo Robinhood)",
        founded: 2011,
        regulated: "Bitstamp Europe S.A. (Luxemburgo) con licencia MiCA",
        eu_available: true,
        maker_pct: 0.30,
        taker_pct: 0.40,
        fee_note: "Spot estándar 0,30 % maker / 0,40 % taker (nivel <10.000 USD); stablecoins y FX con tarifas menores",
        spot_pairs: "~250 pares (EUR, USD, GBP, USDT, USDC)",
        quotes: &["EUR", "USD", "GBP", "USDT", "USDC"],
        kyc: "Obligatorio",
        sepa: "Sí, SEPA",
        testnet: "No hay demo pública general; paper propio de este bot",
        rate_limit: "400 req/s y 10.000 peticiones/10 min por IP",
        api_public: "https://www.bitstamp.net/api/v2",
        api_docs: "https://www.bitstamp.net/api/",
        website: "https://www.bitstamp.net/",
        signup: "https://www.bitstamp.net/account/register/",
        status: "https://status.bitstamp.net/",
        paper_supported: true,
        live_supported: false,
        tags: &["EUR", "SEPA", "MiCA", "Histórico"],
        notes: "Uno de los exchanges más antiguos. Intervalos de velas: 1m, 5m, 15m, 30m, 1h, 2h, 4h, 6h, 12h y 1d (8h no).",
    },
    ExchangeProfile {
        id: "coinbase",
        name: "Coinbase Advanced",
        country: "Estados Unidos y Europa (Luxemburgo)",
        founded: 2012,
        regulated: "Coinbase Inc. (EE. UU.) y entidad europea con licencia MiCA en Luxemburgo",
        eu_available: true,
        maker_pct: 0.60,
        taker_pct: 0.80,
        fee_note: "Advanced Trade nivel inicial 0,60 % maker / 0,80 % taker; baja con volumen y con Coinbase One",
        spot_pairs: "~250-300 pares (USD, EUR, USDC, GBP)",
        quotes: &["USD", "EUR", "USDC", "GBP"],
        kyc: "Obligatorio",
        sepa: "Sí en Europa (transferencia bancaria)",
        testnet: "Sandbox de API y entorno de pruebas",
        rate_limit: "API pública Exchange ~10 req/s por IP; privada ~15 req/s",
        api_public: "https://api.exchange.coinbase.com",
        api_docs: "https://docs.cdp.coinbase.com/",
        website: "https://www.coinbase.com/advanced-trade",
        signup: "https://www.coinbase.com/signup",
        status: "https://status.coinbase.com/",
        paper_supported: false,
        live_supported: false,
        tags: &["Ficha", "Sin conectar", "EE. UU."],
        notes: "Ficha informativa: la conexión de datos aún no está implementada. Su API pública no ofrece un listado masivo de tickers en una sola llamada.",
    },
    ExchangeProfile {
        id: "bitget",
        name: "Bitget",
        country: "Seychelles",
        founded: 2018,
        regulated: "Regulación offshore; entidades locales y licencias en varias jurisdicciones",
        eu_available: true,
        maker_pct: 0.10,
        taker_pct: 0.10,
        fee_note: "Spot 0,10 % / 0,10 %; 0,08 % con token BGB",
        spot_pairs: "600+ mercados (USDT, USDC, EUR, BTC)",
        quotes: &["USDT", "USDC", "EUR", "BTC"],
        kyc: "Obligatorio",
        sepa: "Según entidad/región; revisa disponibilidad local",
        testnet: "Sí, API demo",
        rate_limit: "~6.000 peticiones/min por IP; 10 órdenes/s",
        api_public: "https://api.bitget.com",
        api_docs: "https://www.bitget.com/api-doc/",
        website: "https://www.bitget.com/",
        signup: "https://www.bitget.com/register",
        status: "https://status.bitget.com/",
        paper_supported: false,
        live_supported: false,
        tags: &["Ficha", "Sin conectar", "USDT"],
        notes: "Ficha informativa: conexión pendiente. Fuerte en perpeturos; el bot solo usaría spot.",
    },
    ExchangeProfile {
        id: "gate",
        name: "Gate.io (Gate)",
        country: "Global",
        founded: 2013,
        regulated: "Regulación variable según entidad; no es una entidad MiCA de la UE",
        eu_available: true,
        maker_pct: 0.10,
        taker_pct: 0.10,
        fee_note: "Spot 0,10 % / 0,10 %; 0,09 % con token GT",
        spot_pairs: "Miles de pares (USDT, USDC, EUR, BTC)",
        quotes: &["USDT", "USDC", "EUR", "BTC"],
        kyc: "Obligatorio para retirar y operar",
        sepa: "Limitado; revisa métodos disponibles por región",
        testnet: "Sí, entorno de pruebas de API",
        rate_limit: "Límites por endpoint; ~100 peticiones/s de mercado",
        api_public: "https://api.gateio.ws/api/v4",
        api_docs: "https://www.gate.io/docs/developers/apiv4/",
        website: "https://www.gate.io/",
        signup: "https://www.gate.io/signup",
        status: "https://status.gate.io/",
        paper_supported: false,
        live_supported: false,
        tags: &["Ficha", "Sin conectar", "Muchos pares"],
        notes: "Ficha informativa: conexión pendiente. Muchos pares de baja liquidez; el filtro de volumen es importante.",
    },
    ExchangeProfile {
        id: "mexc",
        name: "MEXC",
        country: "Seychelles",
        founded: 2018,
        regulated: "Regulación offshore; sin licencia MiCA para la UE",
        eu_available: false,
        maker_pct: 0.0,
        taker_pct: 0.05,
        fee_note: "Spot 0 % maker / 0,05 % taker en el nivel base (algunos pares cambian)",
        spot_pairs: "2.500+ pares (USDT, USDC, EUR, BTC)",
        quotes: &["USDT", "USDC", "EUR", "BTC"],
        kyc: "Obligatorio para retirar y según región",
        sepa: "No disponible directamente",
        testnet: "No documentado de forma pública",
        rate_limit: "~500 peticiones/10 s por endpoint",
        api_public: "https://api.mexc.com",
        api_docs: "https://mexcdevelop.github.io/mexc-api/",
        website: "https://www.mexc.com/",
        signup: "https://www.mexc.com/register",
        status: "https://www.mexc.com/support",
        paper_supported: false,
        live_supported: false,
        tags: &["Ficha", "Sin conectar", "Comisión baja"],
        notes: "Ficha informativa: conexión pendiente. Comprueba si acepta clientes de tu país (sin licencia MiCA).",
    },
];

pub fn find(id: &str) -> Option<&'static ExchangeProfile> {
    let id = id.trim().to_lowercase();
    PROFILES.iter().find(|profile| profile.id == id)
}

pub fn is_known(id: &str) -> bool {
    find(id).is_some()
}

pub fn display_name(id: &str) -> String {
    find(id)
        .map(|profile| profile.name.to_string())
        .unwrap_or_else(|| id.to_string())
}

pub fn supports_paper(id: &str) -> bool {
    find(id)
        .map(|profile| profile.paper_supported)
        .unwrap_or(false)
}

pub fn supports_live(id: &str) -> bool {
    find(id)
        .map(|profile| profile.live_supported)
        .unwrap_or(false)
}

pub fn base_url(id: &str) -> Option<&'static str> {
    let id = id.trim().to_lowercase();
    BASE_URLS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, url)| *url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitvavo_is_known_and_supports_live() {
        let profile = find("bitvavo").expect("bitvavo");
        assert!(profile.paper_supported);
        assert!(profile.live_supported);
        assert_eq!(display_name("bitvavo"), "Bitvavo");
    }

    #[test]
    fn unknown_exchange_is_rejected() {
        assert!(find("no-existe").is_none());
        assert!(!supports_paper("no-existe"));
    }

    #[test]
    fn every_paper_profile_has_public_base_url() {
        for profile in PROFILES.iter().filter(|p| p.paper_supported) {
            assert!(
                base_url(profile.id).is_some(),
                "falta URL base para {}",
                profile.id
            );
        }
    }
}
