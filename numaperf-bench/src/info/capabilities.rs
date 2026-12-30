//! Capabilities display functions.

use numaperf::Capabilities;

pub fn print_capabilities(caps: &Capabilities, missing: &[&str], verbose: bool) {
    println!("Capabilities");
    println!("────────────");

    let status = if caps.supports_hard_mode() {
        "SUPPORTED"
    } else {
        "NOT SUPPORTED"
    };
    println!("Hard mode: {}", status);
    println!();

    let check = |ok: bool| if ok { "[+]" } else { "[-]" };

    println!(
        "  {} Strict memory binding (get_mempolicy/mbind probe)",
        check(caps.strict_memory_binding)
    );
    println!(
        "  {} Strict CPU affinity (sched_getaffinity/sched_setaffinity probe)",
        check(caps.strict_cpu_affinity)
    );
    println!(
        "  {} CAP_IPC_LOCK (memory locking)",
        check(caps.memory_locking)
    );
    println!(
        "  {} NUMA balancing disabled",
        check(caps.numa_balancing_disabled)
    );

    if !missing.is_empty() {
        println!();
        println!("  Missing for hard mode:");
        for reason in missing {
            println!("    - {}", reason);
        }
    }

    if verbose {
        println!();
        println!(
            "  Binding your own memory and setting your own thread affinity need no capabilities."
        );
        if !caps.numa_balancing_disabled {
            println!("  Disable NUMA balancing: sudo sysctl -w kernel.numa_balancing=0");
        }
    }

    if caps.is_numa_system() {
        println!();
        println!("NUMA system: yes ({} nodes)", caps.numa_node_count);
    } else {
        println!();
        println!("NUMA system: no (single node or UMA)");
    }
}
