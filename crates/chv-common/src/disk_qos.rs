//! Per-disk I/O QoS vocabulary shared across the control plane, storage
//! carriers, and the Cloud Hypervisor runtime (#1258).
//!
//! QoS is enforced by Cloud Hypervisor's per-disk token buckets
//! (`DiskConfig.rate_limiter_config`), not host cgroups. The control plane
//! validates and persists the operator's intent; the runtime converts it to
//! the exact Cloud Hypervisor JSON shape only when a rate is configured.

use serde::{Deserialize, Serialize};

/// The token-bucket refill window Cloud Hypervisor receives for every
/// configured bucket, in milliseconds. Rates are declared per second, so a
/// one-second refill window makes `size` numerically equal to the declared
/// per-second rate (bytes/s or operations/s).
pub const DISK_QOS_REFILL_TIME_MS: u64 = 1000;

/// Per-disk I/O QoS declared on a volume/disk.
///
/// All fields are optional; an absent field (or an all-`None` value) means no
/// QoS is configured for that dimension/disk. Rates are per second; bursts are
/// optional one-time token-bucket allowances that require their matching
/// sustained rate to be present and positive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskQos {
    /// Sustained bandwidth cap in bytes per second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes_per_sec: Option<i64>,
    /// Sustained I/O operation cap in operations per second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iops: Option<i64>,
    /// Optional one-time bandwidth burst allowance in bytes. Requires
    /// `max_bytes_per_sec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes_burst: Option<i64>,
    /// Optional one-time operations burst allowance. Requires `max_iops`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iops_burst: Option<i64>,
}

impl DiskQos {
    /// Whether no QoS dimension is configured.
    pub fn is_empty(&self) -> bool {
        self.max_bytes_per_sec.is_none()
            && self.max_iops.is_none()
            && self.max_bytes_burst.is_none()
            && self.max_iops_burst.is_none()
    }

    /// Collapse an all-absent QoS value to `None` so unconfigured volumes keep
    /// the historical carrier/payload bytes (no `qos`/`rate_limiter_config`
    /// key).
    pub fn normalize(self) -> Option<Self> {
        if self.is_empty() {
            None
        } else {
            Some(self)
        }
    }

    /// Normalize an optional QoS value: `Some(all-absent)` becomes `None`.
    pub fn normalize_option(qos: Option<Self>) -> Option<Self> {
        qos.and_then(Self::normalize)
    }

    /// Validate coherent, bounded QoS values.
    ///
    /// Every present value must be positive and fit in SQLite's signed 64-bit
    /// INTEGER (the field type already enforces `i64`, this only rejects
    /// non-positive values). A burst without its corresponding sustained rate
    /// is refused rather than silently ignored.
    pub fn validate(&self) -> Result<(), String> {
        validate_positive("max_bytes_per_sec", self.max_bytes_per_sec)?;
        validate_positive("max_iops", self.max_iops)?;
        validate_positive("max_bytes_burst", self.max_bytes_burst)?;
        validate_positive("max_iops_burst", self.max_iops_burst)?;

        if self.max_bytes_burst.is_some() && self.max_bytes_per_sec.is_none() {
            return Err("max_bytes_burst requires max_bytes_per_sec to be configured".to_string());
        }
        if self.max_iops_burst.is_some() && self.max_iops.is_none() {
            return Err("max_iops_burst requires max_iops to be configured".to_string());
        }
        Ok(())
    }

    /// Convert configured QoS to Cloud Hypervisor's
    /// `DiskConfig.rate_limiter_config` JSON object.
    ///
    /// Returns `Ok(None)` when no QoS is configured so callers omit the key
    /// entirely (preserving byte-exact historical payloads). Each configured
    /// dimension becomes a token bucket with `size` equal to the per-second
    /// rate, `refill_time` = [`DISK_QOS_REFILL_TIME_MS`], and
    /// `one_time_burst` emitted only when a burst is set.
    pub fn to_rate_limiter_config(&self) -> Result<Option<serde_json::Value>, String> {
        self.validate()?;
        if self.is_empty() {
            return Ok(None);
        }

        let mut config = serde_json::Map::new();
        if let Some(size) = self.max_bytes_per_sec {
            let mut bucket = serde_json::Map::new();
            bucket.insert("size".to_string(), serde_json::Value::from(size as u64));
            if let Some(burst) = self.max_bytes_burst {
                bucket.insert(
                    "one_time_burst".to_string(),
                    serde_json::Value::from(burst as u64),
                );
            }
            bucket.insert(
                "refill_time".to_string(),
                serde_json::Value::from(DISK_QOS_REFILL_TIME_MS),
            );
            config.insert("bandwidth".to_string(), serde_json::Value::Object(bucket));
        }
        if let Some(size) = self.max_iops {
            let mut bucket = serde_json::Map::new();
            bucket.insert("size".to_string(), serde_json::Value::from(size as u64));
            if let Some(burst) = self.max_iops_burst {
                bucket.insert(
                    "one_time_burst".to_string(),
                    serde_json::Value::from(burst as u64),
                );
            }
            bucket.insert(
                "refill_time".to_string(),
                serde_json::Value::from(DISK_QOS_REFILL_TIME_MS),
            );
            config.insert("ops".to_string(), serde_json::Value::Object(bucket));
        }
        Ok(Some(serde_json::Value::Object(config)))
    }

    /// Validate and normalize a raw carrier value into an optional QoS.
    pub fn validated_option(qos: Option<Self>) -> Result<Option<Self>, String> {
        match Self::normalize_option(qos) {
            Some(qos) => {
                qos.validate()?;
                Ok(Some(qos))
            }
            None => Ok(None),
        }
    }
}

fn validate_positive(field: &str, value: Option<i64>) -> Result<(), String> {
    if let Some(value) = value {
        if value <= 0 {
            return Err(format!("{field} must be positive, got {value}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unconfigured_qos_emits_no_rate_limiter_config() {
        let qos = DiskQos::default();
        assert!(qos.is_empty());
        assert_eq!(qos.normalize(), None);
        assert_eq!(qos.to_rate_limiter_config().unwrap(), None);
    }

    #[test]
    fn token_bucket_json_matches_cloud_hypervisor_shape() {
        let qos = DiskQos {
            max_bytes_per_sec: Some(10_000_000),
            max_iops: Some(500),
            max_bytes_burst: Some(2_000_000),
            max_iops_burst: None,
        };
        assert_eq!(
            qos.to_rate_limiter_config().unwrap(),
            Some(json!({
                "bandwidth": {
                    "size": 10_000_000u64,
                    "one_time_burst": 2_000_000u64,
                    "refill_time": 1000u64
                },
                "ops": {
                    "size": 500u64,
                    "refill_time": 1000u64
                }
            }))
        );
    }

    #[test]
    fn single_dimension_omits_other_bucket() {
        let qos = DiskQos {
            max_iops: Some(100),
            ..DiskQos::default()
        };
        assert_eq!(
            qos.to_rate_limiter_config().unwrap(),
            Some(json!({
                "ops": { "size": 100u64, "refill_time": 1000u64 }
            }))
        );
    }

    #[test]
    fn invalid_qos_is_refused() {
        for (qos, needle) in [
            (
                DiskQos {
                    max_bytes_per_sec: Some(0),
                    ..DiskQos::default()
                },
                "max_bytes_per_sec must be positive",
            ),
            (
                DiskQos {
                    max_iops: Some(-1),
                    ..DiskQos::default()
                },
                "max_iops must be positive",
            ),
            (
                DiskQos {
                    max_bytes_burst: Some(1024),
                    ..DiskQos::default()
                },
                "max_bytes_burst requires max_bytes_per_sec",
            ),
            (
                DiskQos {
                    max_iops_burst: Some(10),
                    ..DiskQos::default()
                },
                "max_iops_burst requires max_iops",
            ),
            (
                DiskQos {
                    max_bytes_per_sec: Some(1024),
                    max_bytes_burst: Some(0),
                    ..DiskQos::default()
                },
                "max_bytes_burst must be positive",
            ),
        ] {
            let err = qos.validate().unwrap_err();
            assert!(err.contains(needle), "{err}");
            assert!(qos.to_rate_limiter_config().is_err());
        }
    }

    #[test]
    fn serde_rejects_unknown_fields_and_omits_absent_fields() {
        let err = serde_json::from_str::<DiskQos>(r#"{"max_iops":1,"bogus":2}"#).unwrap_err();
        assert!(err.to_string().contains("bogus"));
        let qos = DiskQos {
            max_bytes_per_sec: Some(123),
            ..DiskQos::default()
        };
        assert_eq!(
            serde_json::to_string(&qos).unwrap(),
            r#"{"max_bytes_per_sec":123}"#
        );
    }
}
