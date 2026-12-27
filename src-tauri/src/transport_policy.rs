//! Política de transporte: qué conexiones salientes acepta el cliente.
//!
//! - Producción (build de release): toda comunicación con el BFF debe ser `https://`.
//! - Desarrollo (build de debug): además se acepta `http://` solo hacia loopback
//!   (`localhost`, `127.0.0.0/8`, `::1`), para poder levantar el BFF local sin TLS.
//!
//! El modo se decide al compilar (`debug_assertions`), no en tiempo de ejecución,
//! para que nadie pueda relajar la política de un build de producción.

use reqwest::Url;

/// Modo de la política de transporte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Production,
    Development,
}

/// Modo del build actual.
pub fn current_mode() -> Mode {
    if cfg!(debug_assertions) {
        Mode::Development
    } else {
        Mode::Production
    }
}

/// Valida la URL del BFF según el modo del build actual.
pub fn validate_bff_url(raw: &str) -> Result<String, String> {
    validate_bff_url_for(raw, current_mode())
}

/// Valida la URL del BFF para un modo dado. Devuelve la URL normalizada sin `/` final.
pub fn validate_bff_url_for(raw: &str, mode: Mode) -> Result<String, String> {
    let url = Url::parse(raw.trim()).map_err(|_| format!("URL del BFF inválida: «{raw}»"))?;
    let allowed = match url.scheme() {
        "https" => true,
        "http" => mode == Mode::Development && is_loopback(&url),
        _ => false,
    };
    if !allowed {
        return Err(match mode {
            Mode::Production => {
                "Conexión rechazada: el BFF debe usar https://".to_string()
            }
            Mode::Development => {
                "Conexión rechazada: el BFF debe usar https:// (http:// solo se permite hacia localhost)"
                    .to_string()
            }
        });
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Cliente HTTP para el BFF. En producción rechaza cualquier petición o redirección
/// que no sea `https://`.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .https_only(current_mode() == Mode::Production)
        .build()
        .expect("cliente HTTP")
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_is_accepted_in_every_mode() {
        for mode in [Mode::Production, Mode::Development] {
            assert_eq!(
                validate_bff_url_for("https://bff.entropy.example/", mode).unwrap(),
                "https://bff.entropy.example"
            );
        }
    }

    #[test]
    fn production_rejects_plain_http_even_on_loopback() {
        for url in ["http://localhost:7800", "http://127.0.0.1:7800", "http://bff.entropy.example"] {
            let err = validate_bff_url_for(url, Mode::Production).unwrap_err();
            assert!(err.contains("https://"), "{url}: {err}");
        }
    }

    #[test]
    fn development_accepts_plain_http_only_on_loopback() {
        for url in ["http://localhost:7800", "http://127.0.0.1:7800", "http://127.0.0.2", "http://[::1]:7800"] {
            assert!(validate_bff_url_for(url, Mode::Development).is_ok(), "{url}");
        }
        for url in ["http://192.168.1.10:7800", "http://bff.entropy.example", "http://localhost.evil.com"] {
            let err = validate_bff_url_for(url, Mode::Development).unwrap_err();
            assert!(err.contains("https://"), "{url}: {err}");
        }
    }

    #[test]
    fn other_schemes_and_garbage_are_rejected() {
        for mode in [Mode::Production, Mode::Development] {
            for url in ["ftp://bff.entropy.example", "ws://localhost:7800", "bff.entropy.example", ""] {
                assert!(validate_bff_url_for(url, mode).is_err(), "{url}");
            }
        }
    }

    #[test]
    fn development_loopback_check_uses_the_real_host() {
        for url in ["http://localhost@evil.com", "http://localhost:80@evil.com", "http://evil.com#@localhost", "http://localhost."] {
            assert!(validate_bff_url_for(url, Mode::Development).is_err(), "{url}");
        }
        assert_eq!(validate_bff_url_for("HTTP://LOCALHOST:80", Mode::Development).unwrap(), "http://localhost");
        assert_eq!(validate_bff_url_for("http://127.1", Mode::Development).unwrap(), "http://127.0.0.1");
    }
}
