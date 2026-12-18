// SPDX-License-Identifier: GPL-2.0
/*
 * Replace ARM64 __cmpwait WFE instructions with YIELD/NOP in hot kernel
 * locking and wakeup slowpaths on Apple Silicon Hypervisor.framework VMs.
 *
 * Under macOS Hypervisor.framework, an architectural WFE with EventReg==0
 * traps into the hypervisor (~1.3 us per spin iteration vs ~8 ns native).
 * Linux ARM64 inlines __cmpwait_case_* (sevl; wfe; ldxr*; eor; cbnz +8; wfe)
 * into smp_cond_load_relaxed()/smp_cond_load_acquire() with no boot switch.
 *
 * This module scans an allowlisted set of locking/wakeup/IPI functions for
 * the exact 6-instruction __cmpwait block and atomically rewrites only the
 * three architectural HINT instructions (sevl -> nop, first wfe -> nop,
 * second wfe -> yield) using aarch64_insn_patch_text() under cpus_read_lock().
 * Original instructions are restored byte-for-byte when disabled or unloaded.
 */

#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/cpu.h>
#include <linux/dmi.h>
#include <linux/errno.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/kprobes.h>
#include <linux/kstrtox.h>
#include <linux/module.h>
#include <linux/moduleparam.h>
#include <linux/mutex.h>
#include <linux/string.h>
#include <linux/types.h>

#include <asm/byteorder.h>
#include <asm/cputype.h>
#include <asm/page.h>

#ifndef CONFIG_ARM64
#error "pvg_nowfe requires CONFIG_ARM64"
#endif

#ifndef ARM_CPU_IMP_APPLE
#define ARM_CPU_IMP_APPLE	0x61
#endif

#define INSN_NOP		0xd503201fU
#define INSN_YIELD		0xd503203fU
#define INSN_WFE		0xd503205fU
#define INSN_SEVL		0xd50320bfU

#define CMPWAIT_BLOCK_INSNS	6
#define INSNS_PER_SITE		3
#define MAX_CMPWAIT_SITES	128
#define MAX_PATCH_INSNS		(MAX_CMPWAIT_SITES * INSNS_PER_SITE)
#define MAX_SYM_SIZE		(256UL * 1024UL)

typedef unsigned long (*kallsyms_lookup_name_t)(const char *name);
typedef int (*kallsyms_lookup_size_offset_t)(unsigned long addr,
					     unsigned long *symbolsize,
					     unsigned long *offset);
typedef int (*aarch64_insn_patch_text_t)(void *addrs[], u32 insns[], int cnt);

/*
 * Curated allowlist of hot locking, wakeup, and IPI slowpaths that contain
 * smp_cond_load_*() / __cmpwait loops. Fatal halt/panic WFE loops, WFI idle
 * paths, and KVM EL2 code are intentionally excluded.
 */
static const char * const target_syms[] = {
	"queued_spin_lock_slowpath",
	"resilient_queued_spin_lock_slowpath",
	"queued_read_lock_slowpath",
	"queued_write_lock_slowpath",
	"osq_lock",
	"try_to_wake_up",
	"sched_ttwu_pending",
	"task_call_func",
	"futex_wait_requeue_pi",
	"smp_call_function_many_cond",
	"__smp_call_function_single",
};

static DEFINE_MUTEX(nowfe_lock);

static aarch64_insn_patch_text_t patch_text_fn;

static void *patch_addrs[MAX_PATCH_INSNS];
static u32 patch_orig[MAX_PATCH_INSNS];
static u32 patch_new[MAX_PATCH_INSNS];
static int patch_insn_cnt;

static unsigned int total_sites;
static unsigned int total_funcs;

static bool initialized;
static bool patched_active;
static bool nowfe_enabled = true;

static bool force;
module_param(force, bool, 0444);
MODULE_PARM_DESC(force, "Bypass Apple MIDR + QEMU/Guesthouse DMI guard (default false)");

static unsigned int patched_sites;
module_param(patched_sites, uint, 0444);
MODULE_PARM_DESC(patched_sites, "Number of currently patched __cmpwait sites");

static unsigned int patched_funcs;
module_param(patched_funcs, uint, 0444);
MODULE_PARM_DESC(patched_funcs, "Number of functions with active __cmpwait patches");

static bool is_ldxr_insn(u32 insn)
{
	/*
	 * LDXRB / LDXRH / LDXR (32/64-bit) and acquire variants LDAXR*:
	 * bits[31:30]=size, [29:16]=0x085f, [15]=o0 (0=ldxr, 1=ldaxr),
	 * [14:10]=0x1f.
	 */
	return (insn & 0x3fff7c00U) == 0x085f7c00U;
}

static bool is_eor_reg_insn(u32 insn)
{
	/* EOR Wd/Xd, Wn/Xn, Wm/Xm (shifted register, LSL #0). */
	return (insn & 0x7fe0fc00U) == 0x4a000000U;
}

static bool is_cbnz_plus8_insn(u32 insn)
{
	/* CBNZ Wt/Xt, +8 (imm19 == 2). */
	return (insn & 0x7fffffe0U) == 0x35000040U;
}

static bool is_subs_cmp_insn(u32 insn)
{
	/* SUBS/CMP (shifted register LSL #0) or SUBS/CMP (immediate). */
	return (insn & 0x7fe0fc00U) == 0x6b000000U ||
	       (insn & 0x7f800000U) == 0x71000000U;
}

static bool is_bne_plus8_insn(u32 insn)
{
	/* B.NE +8 (imm19 == 2, cond == NE(0x1)). */
	return insn == 0x54000041U;
}

static bool is_cmpwait_block(const u32 p[CMPWAIT_BLOCK_INSNS])
{
	if (p[0] != INSN_SEVL)
		return false;
	if (p[1] != INSN_WFE)
		return false;
	if (!is_ldxr_insn(p[2]))
		return false;

	if (is_eor_reg_insn(p[3]) && is_cbnz_plus8_insn(p[4])) {
		if ((p[3] & 0x1fU) != (p[4] & 0x1fU))
			return false;
	} else if (is_subs_cmp_insn(p[3]) && is_bne_plus8_insn(p[4])) {
		u32 rt = p[2] & 0x1fU;
		u32 rn = (p[3] >> 5) & 0x1fU;
		u32 rm = (p[3] >> 16) & 0x1fU;
		bool is_imm = (p[3] & 0x7f800000U) == 0x71000000U;

		if (rn != rt && (is_imm || rm != rt))
			return false;
	} else {
		return false;
	}

	if (p[5] != INSN_WFE)
		return false;

	return true;
}

static int apply_patches_locked(bool enable)
{
	const u32 *expected = enable ? patch_orig : patch_new;
	u32 *target = enable ? patch_new : patch_orig;
	int i, ret;

	if (enable == patched_active)
		return 0;

	if (patch_insn_cnt == 0) {
		patched_active = enable;
		return 0;
	}

	for (i = 0; i < patch_insn_cnt; i++) {
		u32 cur = le32_to_cpu(*(const __le32 *)patch_addrs[i]);

		if (cur != expected[i]) {
			pr_err("instruction mismatch at %pS: expected 0x%08x, found 0x%08x\n",
			       patch_addrs[i], expected[i], cur);
			return -EFAULT;
		}
	}

	cpus_read_lock();
	ret = patch_text_fn(patch_addrs, target, patch_insn_cnt);
	cpus_read_unlock();
	if (ret) {
		pr_err("aarch64_insn_patch_text(%s) failed: %d\n",
		       enable ? "enable" : "disable", ret);
		return ret;
	}

	patched_active = enable;
	patched_sites = enable ? total_sites : 0;
	patched_funcs = enable ? total_funcs : 0;

	pr_info("%s: %s %u sites (%d insns) across %u functions\n",
		enable ? "enabled" : "disabled",
		enable ? "patched" : "restored",
		total_sites, patch_insn_cnt, total_funcs);

	return 0;
}

static int nowfe_enabled_set(const char *val, const struct kernel_param *kp)
{
	bool want;
	int ret;

	ret = kstrtobool(val, &want);
	if (ret)
		return ret;

	mutex_lock(&nowfe_lock);
	if (!initialized) {
		nowfe_enabled = want;
		mutex_unlock(&nowfe_lock);
		return 0;
	}

	ret = apply_patches_locked(want);
	if (!ret)
		nowfe_enabled = want;
	mutex_unlock(&nowfe_lock);

	return ret;
}

static int nowfe_enabled_get(char *buffer, const struct kernel_param *kp)
{
	bool cur;

	mutex_lock(&nowfe_lock);
	cur = nowfe_enabled;
	mutex_unlock(&nowfe_lock);

	return scnprintf(buffer, PAGE_SIZE, "%u\n", cur ? 1U : 0U);
}

static const struct kernel_param_ops nowfe_enabled_ops = {
	.set = nowfe_enabled_set,
	.get = nowfe_enabled_get,
};

module_param_cb(enabled, &nowfe_enabled_ops, &nowfe_enabled, 0644);
MODULE_PARM_DESC(enabled, "Enable WFE->YIELD patching in __cmpwait slowpaths (0|1, default 1)");

static bool __init platform_supported(void)
{
	u32 impl = MIDR_IMPLEMENTOR(read_cpuid_id());
	const char *vendor = dmi_get_system_info(DMI_SYS_VENDOR);
	bool is_apple = (impl == ARM_CPU_IMP_APPLE);
	bool is_vm = dmi_match(DMI_SYS_VENDOR, "QEMU") ||
		     dmi_match(DMI_SYS_VENDOR, "Guesthouse");

	if (force) {
		pr_info("platform guard bypassed via force=1 (midr_impl=0x%02x, dmi_vendor=%s)\n",
			impl, vendor ? vendor : "unknown");
		return true;
	}

	if (!is_apple || !is_vm) {
		pr_info("unsupported platform (midr_impl=0x%02x, dmi_vendor=%s); skipping\n",
			impl, vendor ? vendor : "unknown");
		return false;
	}

	return true;
}

static int __init resolve_kernel_helpers(kallsyms_lookup_name_t *out_lookup,
					 kallsyms_lookup_size_offset_t *out_size)
{
#ifdef CONFIG_KPROBES
	struct kprobe kp = {
		.symbol_name = "kallsyms_lookup_name",
	};
	kallsyms_lookup_name_t lookup_fn;
	unsigned long addr;
	int ret;

	ret = register_kprobe(&kp);
	if (ret < 0) {
		pr_err("failed to probe kallsyms_lookup_name: %d\n", ret);
		return ret;
	}
	lookup_fn = (kallsyms_lookup_name_t)kp.addr;
	unregister_kprobe(&kp);

	if (!lookup_fn) {
		pr_err("kallsyms_lookup_name resolved to NULL\n");
		return -ENOENT;
	}

	addr = lookup_fn("kallsyms_lookup_size_offset");
	if (!addr) {
		pr_err("failed to resolve kallsyms_lookup_size_offset\n");
		return -ENOENT;
	}
	*out_size = (kallsyms_lookup_size_offset_t)addr;

	addr = lookup_fn("aarch64_insn_patch_text");
	if (!addr) {
		pr_err("failed to resolve aarch64_insn_patch_text\n");
		return -ENOENT;
	}
	patch_text_fn = (aarch64_insn_patch_text_t)addr;
	*out_lookup = lookup_fn;

	return 0;
#else
	pr_err("CONFIG_KPROBES is required to resolve kallsyms_lookup_name\n");
	return -EOPNOTSUPP;
#endif
}

static int __init record_site(const __le32 *site)
{
	if (patch_insn_cnt + INSNS_PER_SITE > MAX_PATCH_INSNS) {
		pr_err("patch table overflow (max %d sites)\n", MAX_CMPWAIT_SITES);
		return -ENOSPC;
	}

	/* [0] sevl -> nop */
	patch_addrs[patch_insn_cnt] = (void *)&site[0];
	patch_orig[patch_insn_cnt] = INSN_SEVL;
	patch_new[patch_insn_cnt] = INSN_NOP;
	patch_insn_cnt++;

	/* [1] first wfe -> nop */
	patch_addrs[patch_insn_cnt] = (void *)&site[1];
	patch_orig[patch_insn_cnt] = INSN_WFE;
	patch_new[patch_insn_cnt] = INSN_NOP;
	patch_insn_cnt++;

	/* [5] second wfe -> yield */
	patch_addrs[patch_insn_cnt] = (void *)&site[5];
	patch_orig[patch_insn_cnt] = INSN_WFE;
	patch_new[patch_insn_cnt] = INSN_YIELD;
	patch_insn_cnt++;

	return 0;
}

static int __init scan_target_symbol(const char *sym_name,
				     kallsyms_lookup_name_t lookup_fn,
				     kallsyms_lookup_size_offset_t size_fn,
				     unsigned int *sites_found)
{
	unsigned long sym_addr, sym_size = 0, sym_off = 0;
	const __le32 *base;
	size_t n_words, w;
	unsigned int matched = 0;
	int ret;

	*sites_found = 0;

	sym_addr = lookup_fn(sym_name);
	if (!sym_addr) {
		pr_debug("symbol %s not present in this kernel\n", sym_name);
		return 0;
	}

	if (!size_fn(sym_addr, &sym_size, &sym_off) || sym_off != 0) {
		pr_warn("skipping %s: could not determine symbol bounds\n", sym_name);
		return 0;
	}

	if ((sym_addr & 3UL) != 0 || sym_size < CMPWAIT_BLOCK_INSNS * sizeof(u32) ||
	    sym_size > MAX_SYM_SIZE) {
		pr_warn("skipping %s: unexpected bounds (size=%lu)\n", sym_name, sym_size);
		return 0;
	}

	base = (const __le32 *)sym_addr;
	n_words = sym_size / sizeof(u32);

	for (w = 0; w + CMPWAIT_BLOCK_INSNS <= n_words; ) {
		u32 insns[CMPWAIT_BLOCK_INSNS];
		int k;

		for (k = 0; k < CMPWAIT_BLOCK_INSNS; k++)
			insns[k] = le32_to_cpu(base[w + k]);

		if (is_cmpwait_block(insns)) {
			ret = record_site(&base[w]);
			if (ret)
				return ret;
			matched++;
			w += CMPWAIT_BLOCK_INSNS;
		} else {
			w++;
		}
	}

	*sites_found = matched;
	return 0;
}

static int __init pvg_nowfe_init(void)
{
	kallsyms_lookup_name_t lookup_fn = NULL;
	kallsyms_lookup_size_offset_t size_fn = NULL;
	char summary[512];
	size_t pos = 0;
	size_t i;
	int ret;

	if (!platform_supported())
		return -ENODEV;

	ret = resolve_kernel_helpers(&lookup_fn, &size_fn);
	if (ret)
		return ret;

	summary[0] = '\0';
	for (i = 0; i < ARRAY_SIZE(target_syms); i++) {
		unsigned int count = 0;

		ret = scan_target_symbol(target_syms[i], lookup_fn, size_fn, &count);
		if (ret)
			return ret;

		if (count > 0) {
			total_funcs++;
			total_sites += count;
			pos += scnprintf(summary + pos, sizeof(summary) - pos,
					 "%s%s(%u)", pos ? " " : "",
					 target_syms[i], count);
		}
	}

	if (total_sites == 0) {
		pr_warn("no __cmpwait sites matched across %zu target functions\n",
			ARRAY_SIZE(target_syms));
	} else {
		pr_info("matched %u sites (%d insns) in %u/%zu functions: %s\n",
			total_sites, patch_insn_cnt, total_funcs,
			ARRAY_SIZE(target_syms), summary);
	}

	mutex_lock(&nowfe_lock);
	initialized = true;
	if (nowfe_enabled) {
		ret = apply_patches_locked(true);
		if (ret) {
			initialized = false;
			nowfe_enabled = false;
			mutex_unlock(&nowfe_lock);
			return ret;
		}
	} else {
		pr_info("loaded disabled (enabled=0); write 1 to parameters/enabled to activate\n");
	}
	mutex_unlock(&nowfe_lock);

	return 0;
}
module_init(pvg_nowfe_init);

static void __exit pvg_nowfe_exit(void)
{
	mutex_lock(&nowfe_lock);
	if (patched_active) {
		int ret = apply_patches_locked(false);

		if (ret)
			pr_err("failed to restore instructions on unload: %d\n", ret);
	}
	initialized = false;
	mutex_unlock(&nowfe_lock);
}
module_exit(pvg_nowfe_exit);

MODULE_DESCRIPTION("Replace ARM64 __cmpwait WFE with YIELD in hot locking/wakeup paths under Apple HVF");
MODULE_LICENSE("GPL");
