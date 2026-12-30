use std::process::Command;

fn info(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_numaperf-bench"))
        .arg("info")
        .args(args)
        .output()
        .expect("run info command");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn text_and_json_report_probes_and_failure_reasons() {
    let json: serde_json::Value =
        serde_json::from_str(&info(&["capabilities", "--format", "json"])).unwrap();
    let text = info(&["capabilities", "--verbose"]);
    for (field, label) in [
        (
            "strict_memory_binding",
            "Strict memory binding (get_mempolicy/mbind probe)",
        ),
        (
            "strict_cpu_affinity",
            "Strict CPU affinity (sched_getaffinity/sched_setaffinity probe)",
        ),
        ("memory_locking", "CAP_IPC_LOCK (memory locking)"),
    ] {
        let check = if json[field].as_bool().expect("boolean field") {
            "[+]"
        } else {
            "[-]"
        };
        assert!(text.contains(&format!("{check} {label}")), "{text}");
    }
    let missing = json["missing_for_hard_mode"]
        .as_array()
        .expect("diagnostic array");
    assert_eq!(json["hard_mode_supported"], missing.is_empty());
    for reason in missing {
        assert!(text.contains(reason.as_str().unwrap()), "{text}");
    }
    assert!(!text.contains("CAP_SYS_ADMIN"));
    assert!(!text.contains("setcap"));

    let all: serde_json::Value = serde_json::from_str(&info(&["--format", "json"])).unwrap();
    assert_eq!(all["capabilities"], json);
}
