# Hard Mode Guide

Hard mode provides strict enforcement of NUMA locality guarantees. When hard mode is enabled, operations fail if locality constraints cannot be guaranteed, rather than silently degrading.

## Why Hard Mode?

In soft mode (the default), numaperf makes best-effort attempts at locality but continues even when optimal placement isn't possible. This is convenient but can lead to:

- **Silent performance degradation**: Cross-node memory access without warning
- **Unpredictable latencies**: Some requests hit local memory, others don't
- **Difficult debugging**: Hard to tell if performance issues are NUMA-related

Hard mode ensures that if your application starts successfully, you have guaranteed locality. If guarantees can't be met, you'll know immediately.

## Capability Requirements

Hard mode needs working memory-binding and affinity syscalls, plus the kernel settings below.

### Required Capabilities

No capability is required for `mbind(MPOL_BIND)` or `set_mempolicy` on your own memory, or `sched_setaffinity` on your own threads. `MPOL_MF_MOVE_ALL` requires `CAP_SYS_NICE`, but numaperf passes no migration flags. See [mbind(2)](https://man7.org/linux/man-pages/man2/mbind.2.html) and [sched_setaffinity(2)](https://man7.org/linux/man-pages/man2/sched_setaffinity.2.html).

`Capabilities::detect()` probes `get_mempolicy` and `mbind` on a small scratch mapping, then unmaps it. It also reads and reapplies the current thread's affinity mask, preserving it. `CAP_IPC_LOCK` is still reported separately for memory locking; it is not a hard-mode requirement.

Container seccomp filters can block these syscalls with `EPERM`. Docker's [default profile](https://github.com/moby/profiles/blob/main/seccomp/default.json) allows the memory-policy calls with `CAP_SYS_NICE`. Use `--cap-add SYS_NICE` or a custom seccomp profile allowing `get_mempolicy`, `mbind`, and `set_mempolicy`; `CAP_SYS_ADMIN` is not required. Affinity needs its syscalls allowed, not an extra capability.

On `mbind` EPERM, soft mode reports best-effort with the requested policy **not applied**. It does not retry with `Preferred`; hard mode returns an error.

### Required Kernel Settings

| Setting | Purpose | How to Set |
|---------|---------|------------|
| `kernel.numa_balancing=0` | Prevent automatic page migration | `sysctl -w kernel.numa_balancing=0` |

## Checking Capabilities

Use `Capabilities::detect_with_diagnostics()` to check your system and retain probe failure reasons:

```rust
use numaperf::Capabilities;

fn main() {
    let (caps, missing) = Capabilities::detect_with_diagnostics();

    println!("System Capabilities:");
    println!("  NUMA nodes: {}", caps.numa_node_count);
    println!("  Strict memory binding: {}", caps.strict_memory_binding);
    println!("  Strict CPU affinity: {}", caps.strict_cpu_affinity);
    println!("  Memory locking: {}", caps.memory_locking);
    println!("  NUMA balancing disabled: {}", caps.numa_balancing_disabled);

    if caps.supports_hard_mode() {
        println!("\nHard mode is SUPPORTED");
    } else {
        println!("\nHard mode is NOT supported. Missing:");
        for cap in missing {
            println!("  - {}", cap);
        }
    }
}
```

## Enabling Capabilities

On an ordinary Linux host, run your application as an unprivileged user. Check syscall access with:

```bash
numaperf-bench info capabilities --verbose
numaperf-bench info capabilities --format json
```

Both formats include failure reasons; JSON retains the existing boolean fields and adds `missing_for_hard_mode`.

For Docker's default seccomp profile:

```bash
docker run --cap-add SYS_NICE myimage
```

A custom seccomp profile can allow the memory-policy calls without adding capabilities. For systemd services, ensure any `SystemCallFilter` allows the memory-policy and affinity calls. Grant `CAP_IPC_LOCK` separately only if your application needs memory locking beyond its resource limit.

## Disabling NUMA Balancing

Check current status:

```bash
cat /proc/sys/kernel/numa_balancing
# 0 = disabled, 1 = enabled
```

Disable temporarily:

```bash
sudo sysctl -w kernel.numa_balancing=0
```

Disable permanently (survives reboot):

```bash
echo "kernel.numa_balancing = 0" | sudo tee /etc/sysctl.d/99-numa.conf
sudo sysctl --system
```

## Using Hard Mode

### Executor with Hard Mode

```rust
use numaperf::{NumaExecutor, Topology, HardMode};
use std::sync::Arc;

fn main() -> Result<(), numaperf::NumaError> {
    let topo = Arc::new(Topology::discover()?);

    // Enable hard mode - will fail if workers can't be pinned
    let exec = NumaExecutor::builder(Arc::clone(&topo))
        .hard_mode(HardMode::Strict)
        .workers_per_node(2)
        .build()?;

    // If we get here, workers are guaranteed to be pinned
    exec.submit_to_node(topo.numa_nodes()[0].id(), || {
        println!("Running on pinned worker");
    });

    exec.shutdown();
    Ok(())
}
```

### Thread Pinning with Hard Mode

```rust
use numaperf::{ScopedPin, CpuSet, HardMode};

fn main() -> Result<(), numaperf::NumaError> {
    let cpus = CpuSet::parse("0-3").expect("valid CPU set");

    // Strict mode - fail if pinning can't be verified
    let _pin = ScopedPin::pin_current_with_mode(cpus, HardMode::Strict)?;

    // If we get here, we're guaranteed to be pinned to CPUs 0-3
    println!("Strictly pinned to CPUs 0-3");

    Ok(())
}
```

### Memory Allocation with Hard Mode

```rust
use numaperf::{NumaRegion, MemPolicy, NodeMask, NodeId, HardMode, Prefault};

fn main() -> Result<(), numaperf::NumaError> {
    let nodes = NodeMask::single(NodeId::new(0));

    // Strict mode - fail if binding can't be guaranteed
    let region = NumaRegion::anon_with_mode(
        1024 * 1024,
        MemPolicy::Bind(nodes),
        Default::default(),
        Prefault::Touch,
        HardMode::Strict,
    )?;

    // If we get here, memory is guaranteed to be on node 0
    println!("Allocated {} bytes strictly on node 0", region.len());

    Ok(())
}
```

## Error Handling

Hard mode failures return `NumaError::HardModeUnavailable`:

```rust
use numaperf::{NumaExecutor, Topology, HardMode, NumaError};
use std::sync::Arc;

fn main() {
    let topo = Arc::new(Topology::discover().expect("topology"));

    match NumaExecutor::builder(Arc::clone(&topo))
        .hard_mode(HardMode::Strict)
        .workers_per_node(2)
        .build()
    {
        Ok(exec) => {
            println!("Hard mode executor created successfully");
            exec.shutdown();
        }
        Err(NumaError::HardModeUnavailable { feature, reason }) => {
            eprintln!("Hard mode failed for {}: {}", feature, reason);
            eprintln!("Falling back to soft mode...");

            // Create soft mode executor instead
            let exec = NumaExecutor::builder(topo)
                .hard_mode(HardMode::Soft)
                .workers_per_node(2)
                .build()
                .expect("soft mode should succeed");
            exec.shutdown();
        }
        Err(e) => {
            eprintln!("Unexpected error: {}", e);
        }
    }
}
```

## Hard Mode Checklist

Before deploying with hard mode:

- [ ] Verify NUMA hardware is present (`lscpu | grep NUMA`)
- [ ] Check kernel NUMA support (`cat /proc/cmdline | grep numa`)
- [ ] Disable NUMA balancing (`cat /proc/sys/kernel/numa_balancing` should be 0)
- [ ] Verify memory-binding and affinity probes succeed in the deployment environment
- [ ] Test with `Capabilities::detect()` in your startup code
- [ ] Handle `HardModeUnavailable` errors gracefully
- [ ] Monitor locality metrics in production

## Soft Mode Fallback Pattern

A common pattern is to try hard mode and fall back to soft mode:

```rust
use numaperf::{NumaExecutor, Topology, HardMode, Capabilities};
use std::sync::Arc;

fn create_executor(topo: Arc<Topology>) -> numaperf::NumaExecutor {
    let caps = Capabilities::detect();

    let mode = if caps.supports_hard_mode() {
        println!("Using hard mode");
        HardMode::Strict
    } else {
        println!("Hard mode unavailable, using soft mode");
        for cap in caps.missing_for_hard_mode() {
            println!("  Missing: {}", cap);
        }
        HardMode::Soft
    };

    NumaExecutor::builder(topo)
        .hard_mode(mode)
        .workers_per_node(2)
        .build()
        .expect("executor creation should succeed")
}
```

## Troubleshooting

### "Hard mode unavailable: permission denied"

**Cause**: A syscall is blocked, likely by seccomp.

**Fix**: Check `numaperf-bench info capabilities --verbose`. For Docker's memory-policy restrictions, use `--cap-add SYS_NICE` or a custom seccomp profile allowing the required syscalls. Own-thread affinity needs no capability.

### "Hard mode unavailable: affinity not fully applied"

**Cause**: Requested CPUs are offline or isolated

**Fix**: Check available CPUs with `nproc` and CPU isolation settings

### "Hard mode unavailable: NUMA balancing is enabled"

**Cause**: Kernel is configured to automatically migrate pages

**Fix**: Disable with `sysctl -w kernel.numa_balancing=0`

### Performance worse with hard mode

**Cause**: Load imbalance when work stealing is restricted

**Fix**: Consider using `StealPolicy::LocalThenSocketThenRemote` instead of `LocalOnly`

## See Also

- [Getting Started](getting-started.md) - Basic usage guide
- [Kernel Requirements](kernel-requirements.md) - Platform support details
- [Architecture](architecture.md) - Design overview
