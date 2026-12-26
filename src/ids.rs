id_type!(UserId);
id_type!(DeviceId);
id_type!(JobId);
id_type!(AgentRunId);
id_type!(ToolCallId);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v7_roundtrips_and_sorts_by_creation() {
        let (a, b) = (JobId::new(), JobId::new());
        assert_eq!(a.0.get_version_num(), 7);
        assert!(a < b);
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, format!("\"{}\"", a));
        assert_eq!(serde_json::from_str::<JobId>(&json).unwrap(), a);
        assert_eq!(a.to_string().parse::<JobId>().unwrap(), a);
        assert!("nope".parse::<JobId>().is_err());
    }
}
