//! Configuration from environment variables. Durations are ISO-8601 (`PT1M`, `PT0.5S`).

use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid configuration: {0}")]
pub struct ConfigError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Feed,
    Broker,
}

#[derive(Debug, Clone)]
pub struct DbConfig {
    /// `postgres://host:port/database` (credentials may be given here or separately).
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub schema: String,
    pub max_connections: u32,
}

#[derive(Debug, Clone)]
pub struct BrokerConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub address: String,
}

#[derive(Debug, Clone)]
pub struct CourierConfig {
    pub enabled: bool,
    pub step_interval: Duration,
    pub jitter: Duration,
    pub failure_rate: f64,
    pub max_attempts: i32,
    pub seed: String,
    /// How often the scheduler looks for due deliveries.
    pub tick: Duration,
}

#[derive(Debug, Clone)]
pub struct EventsConfig {
    pub enabled: bool,
    pub transport: Transport,
    pub poll_interval: Duration,
    pub max_age: Duration,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub db: DbConfig,
    pub backend_base_url: String,
    pub service_token: Option<String>,
    pub jwks_refresh_interval: Duration,
    pub events: EventsConfig,
    pub broker: BrokerConfig,
    pub courier: CourierConfig,
    pub json_logs: bool,
    /// `APP_BUG_MODE`: planted training defects (`crate::bugs`); refused in production.
    pub bug_mode: bool,
}

/// The only message of a bug-mode start in production.
pub const BUG_MODE_IN_PRODUCTION: &str =
    "APP_BUG_MODE must be off in production: it plants defects for training";

struct Env<'a>(&'a HashMap<String, String>);

impl Env<'_> {
    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
    }

    fn string(&self, name: &str, default: &str) -> String {
        self.get(name).unwrap_or(default).to_owned()
    }

    fn bool(&self, name: &str, default: bool) -> Result<bool, ConfigError> {
        match self.get(name).map(str::to_ascii_lowercase).as_deref() {
            None => Ok(default),
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            Some(other) => Err(ConfigError(format!(
                "{name} must be true or false, not {other}"
            ))),
        }
    }

    fn duration(&self, name: &str, default: &str) -> Result<Duration, ConfigError> {
        let text = self.get(name).unwrap_or(default);
        parse_duration(text)
            .ok_or_else(|| ConfigError(format!("{name} must be an ISO-8601 duration, not {text}")))
    }

    fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T, ConfigError> {
        match self.get(name) {
            None => Ok(default),
            Some(text) => text
                .parse()
                .map_err(|_| ConfigError(format!("{name} is not a valid number: {text}"))),
        }
    }
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_map(&std::env::vars().collect())
    }

    pub fn from_map(vars: &HashMap<String, String>) -> Result<Self, ConfigError> {
        let env = Env(vars);
        let transport = match env
            .string("EVENTS_TRANSPORT", "feed")
            .to_ascii_lowercase()
            .as_str()
        {
            "feed" => Transport::Feed,
            "broker" => Transport::Broker,
            other => {
                return Err(ConfigError(format!(
                    "EVENTS_TRANSPORT must be feed or broker, not {other}"
                )));
            }
        };
        let failure_rate: f64 = env.number("DELIVERY_COURIER_FAILURE_RATE", 0.2)?;
        if !(0.0..=1.0).contains(&failure_rate) {
            return Err(ConfigError(
                "DELIVERY_COURIER_FAILURE_RATE must be between 0 and 1".into(),
            ));
        }
        let max_attempts: i32 = env.number("DELIVERY_COURIER_MAX_ATTEMPTS", 2)?;
        if !(1..=5).contains(&max_attempts) {
            return Err(ConfigError(
                "DELIVERY_COURIER_MAX_ATTEMPTS must be between 1 and 5".into(),
            ));
        }
        let step_interval = env.duration("DELIVERY_COURIER_STEP_INTERVAL", "PT1M")?;
        if step_interval.is_zero() {
            return Err(ConfigError(
                "DELIVERY_COURIER_STEP_INTERVAL must be positive".into(),
            ));
        }
        let (host, port) = broker_endpoint(&env.string("BROKER_URL", "amqp://localhost:61616"))?;
        let schema = env.string("DATABASE_SCHEMA", "delivery");
        if !schema.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            return Err(ConfigError(
                "DATABASE_SCHEMA may hold only lower-case letters and underscores".into(),
            ));
        }
        let bug_mode = env.bool("APP_BUG_MODE", false)?;
        let production = env
            .get("APP_DEPLOYMENT")
            .is_some_and(|d| d.eq_ignore_ascii_case("production"));
        if bug_mode && production {
            return Err(ConfigError(BUG_MODE_IN_PRODUCTION.into()));
        }
        Ok(Self {
            port: env.number("SERVER_PORT", 4006)?,
            db: DbConfig {
                url: env.string("DATABASE_URL", "postgres://localhost:5432/testdb"),
                username: env.get("DATABASE_USERNAME").map(ToOwned::to_owned),
                password: env.get("DATABASE_PASSWORD").map(ToOwned::to_owned),
                schema,
                max_connections: env.number("DATABASE_MAX_CONNECTIONS", 4)?,
            },
            backend_base_url: env
                .string("BACKEND_BASE_URL", "http://localhost:4001")
                .trim_end_matches('/')
                .to_owned(),
            service_token: env.get("DELIVERY_SERVICE_TOKEN").map(ToOwned::to_owned),
            jwks_refresh_interval: env.duration("JWT_JWKS_REFRESH_INTERVAL", "PT10S")?,
            events: EventsConfig {
                enabled: env.bool("EVENTS_ENABLED", true)?,
                transport,
                poll_interval: env.duration("EVENTS_POLL_INTERVAL", "PT5S")?,
                max_age: env.duration("EVENTS_MAX_AGE", "PT24H")?,
            },
            broker: BrokerConfig {
                host,
                port,
                user: env.string("BROKER_USER", "admin"),
                password: env.string("BROKER_PASSWORD", "admin"),
                address: env.string("EVENTS_BROKER_ADDRESS", "awesome.commerce.events"),
            },
            courier: CourierConfig {
                enabled: env.bool("DELIVERY_COURIER_ENABLED", true)?,
                step_interval,
                jitter: env.duration("DELIVERY_COURIER_JITTER", "PT0S")?,
                failure_rate,
                max_attempts,
                seed: env.string("DELIVERY_COURIER_SEED", "awesome"),
                tick: env.duration("DELIVERY_COURIER_TICK", "PT1S")?,
            },
            json_logs: env
                .string("LOG_FORMAT", "text")
                .eq_ignore_ascii_case("json"),
            bug_mode,
        })
    }
}

/// `amqp://host:port` or `tcp://host:port` (the stack's Artemis URL); port defaults to 61616.
fn broker_endpoint(url: &str) -> Result<(String, u16), ConfigError> {
    let rest = url
        .strip_prefix("amqp://")
        .or_else(|| url.strip_prefix("tcp://"))
        .ok_or_else(|| {
            ConfigError(format!(
                "BROKER_URL must start with amqp:// or tcp://: {url}"
            ))
        })?;
    let rest = rest.split(['/', '?']).next().unwrap_or_default();
    match rest.rsplit_once(':') {
        Some((host, port)) => port
            .parse()
            .map(|port| (host.to_owned(), port))
            .map_err(|_| ConfigError(format!("BROKER_URL has an invalid port: {url}"))),
        None if !rest.is_empty() => Ok((rest.to_owned(), 61616)),
        None => Err(ConfigError(format!("BROKER_URL has no host: {url}"))),
    }
}

/// ISO-8601 time durations: `PT1H30M`, `PT0.5S`, `P1D`, `PT0S`. Case-insensitive.
#[must_use]
pub fn parse_duration(text: &str) -> Option<Duration> {
    let upper = text.trim().to_ascii_uppercase();
    let rest = upper.strip_prefix('P')?;
    let (days, time) = match rest.split_once('T') {
        Some((days, time)) => (days, Some(time)),
        None => (rest, None),
    };
    let mut total = 0f64;
    let mut any = false;
    if !days.is_empty() {
        total += days.strip_suffix('D')?.parse::<f64>().ok()? * 86_400.0;
        any = true;
    }
    if let Some(time) = time {
        let mut number = String::new();
        for c in time.chars() {
            match c {
                '0'..='9' | '.' => number.push(c),
                'H' | 'M' | 'S' => {
                    let value: f64 = number.parse().ok()?;
                    number.clear();
                    total += value
                        * match c {
                            'H' => 3600.0,
                            'M' => 60.0,
                            _ => 1.0,
                        };
                    any = true;
                }
                _ => return None,
            }
        }
        if !number.is_empty() {
            return None;
        }
    }
    (any && total.is_finite() && total >= 0.0).then(|| Duration::from_secs_f64(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        Config::from_map(
            &pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn durations_follow_iso_8601() {
        assert_eq!(parse_duration("PT1M"), Some(Duration::from_secs(60)));
        assert_eq!(parse_duration("pt0.5s"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("PT1H30M"), Some(Duration::from_mins(90)));
        assert_eq!(parse_duration("P1D"), Some(Duration::from_hours(24)));
        assert_eq!(parse_duration("PT0S"), Some(Duration::ZERO));
        for bad in ["", "P", "PT", "1M", "PT1X", "PT5", "PT-1S"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn defaults_describe_a_local_feed_consumer() {
        let config = config(&[]).unwrap();
        assert_eq!(config.port, 4006);
        assert_eq!(config.events.transport, Transport::Feed);
        assert_eq!(config.courier.step_interval, Duration::from_secs(60));
        assert!((config.courier.failure_rate - 0.2).abs() < f64::EPSILON);
        assert_eq!(config.courier.max_attempts, 2);
        assert_eq!(config.db.schema, "delivery");
        assert_eq!(config.broker.host, "localhost");
        assert!(config.service_token.is_none());
        assert!(!config.bug_mode);
    }

    #[test]
    fn bug_mode_is_refused_in_production_only() {
        for deployment in ["production", " Production ", "PRODUCTION"] {
            let error =
                config(&[("APP_BUG_MODE", "true"), ("APP_DEPLOYMENT", deployment)]).unwrap_err();
            assert_eq!(error, ConfigError(BUG_MODE_IN_PRODUCTION.into()));
        }
        assert!(config(&[("APP_BUG_MODE", "true")]).unwrap().bug_mode);
        assert!(
            config(&[("APP_BUG_MODE", "TRUE"), ("APP_DEPLOYMENT", "local")])
                .unwrap()
                .bug_mode
        );
        for off in [
            vec![("APP_BUG_MODE", "false"), ("APP_DEPLOYMENT", "production")],
            vec![("APP_BUG_MODE", ""), ("APP_DEPLOYMENT", "production")],
            vec![("APP_DEPLOYMENT", "production")],
        ] {
            assert!(!config(&off).unwrap().bug_mode, "{off:?}");
        }
        assert!(config(&[("APP_BUG_MODE", "maybe")]).is_err());
    }

    #[test]
    fn the_stack_broker_url_is_accepted() {
        let config = config(&[
            ("BROKER_URL", "tcp://activemq:61616"),
            ("EVENTS_TRANSPORT", "BROKER"),
        ])
        .unwrap();
        assert_eq!(
            (config.broker.host.as_str(), config.broker.port),
            ("activemq", 61616)
        );
        assert_eq!(config.events.transport, Transport::Broker);
        assert_eq!(broker_endpoint("amqp://b").unwrap(), ("b".into(), 61616));
    }

    #[test]
    fn invalid_values_are_refused() {
        for pairs in [
            vec![("EVENTS_TRANSPORT", "kafka")],
            vec![("DELIVERY_COURIER_FAILURE_RATE", "1.5")],
            vec![("DELIVERY_COURIER_MAX_ATTEMPTS", "0")],
            vec![("DELIVERY_COURIER_STEP_INTERVAL", "PT0S")],
            vec![("DELIVERY_COURIER_ENABLED", "yes")],
            vec![("BROKER_URL", "http://x")],
            vec![("DATABASE_SCHEMA", "x; drop")],
            vec![("SERVER_PORT", "port")],
        ] {
            assert!(config(&pairs).is_err(), "{pairs:?}");
        }
    }
}
