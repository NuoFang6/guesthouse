// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
// What the TPM's state looks like, for src/engine/nv.rs. TCG's code writes its structures into the state as they
// are, so another version of it, or another switch in build.ps1, may read an old state wrongly. These numbers are
// kept with the state, and one with others is refused.
//
// It is also where the build stops if anything of the simulator for developers is still switched on.

#include "Tpm.h"

// Without this a switch that TCG renames would count as one that is off.
#pragma warning(error : 4668)

#if SIMULATION || DEBUG || USE_DEBUG_RNG || USE_RSA_KEY_CACHE || USE_KEY_CACHE_FILE || RSA_INSTRUMENT || DRBG_DEBUG_PRINT \
    || CERTIFYX509_DEBUG || ENABLE_TPM_DEBUG_PRINT || ENABLE_TPM_DEBUG_TRACE || ENABLE_CRYPTO_DEBUG || CRYPTO_LIB_REPORTING
#  error "This is TCG's simulator for developers, with keys and random numbers that anybody knows."
#endif
#if ALLOW_FORCE_FAILURE_MODE || SKIP_PROOF_ERRORS || !USE_SPEC_COMPLIANT_PROOFS || !FIPS_COMPLIANT || !_DRBG_STATE_SAVE
#  error "A check or a proof is switched off."
#endif
#if !ENABLE_SELF_TESTS || !RUNTIME_SIZE_CHECKS || !COMPILER_CHECKS || !LIBRARY_COMPATIBILITY_CHECK || !FAIL_TRACE
#  error "The TPM doesn't test itself."
#endif
#if VENDOR_COMMAND_ARRAY_COUNT || VENDOR_PERMANENT_AUTH_ENABLED || CC_FieldUpgradeStart || CC_FirmwareRead || ACT_SUPPORT \
    || SEC_CHANNEL_SUPPORT || FW_LIMITED_SUPPORT || SVN_LIMITED_SUPPORT
#  error "src/engine/platform.rs has nothing for this."
#endif
#if !EXTERNAL_NV || LONGJMP_SUPPORTED || CLOCK_STOPS
#  error "src/engine is made for the other way."
#endif
#if MAX_COMMAND_SIZE != 0x1000 - 0x80 || MAX_RESPONSE_SIZE != MAX_COMMAND_SIZE
#  error "The registers of the VMM's TPM take commands of another size."
#endif

const UINT32 guesthouse_tpm_nv_size = NV_MEMORY_SIZE;

const UINT32 guesthouse_tpm_layout[12] = {
    NV_MEMORY_SIZE,
    sizeof(PERSISTENT_DATA),
    sizeof(STATE_RESET_DATA),
    sizeof(STATE_CLEAR_DATA),
    sizeof(ORDERLY_DATA),
    RAM_INDEX_SPACE,
    sizeof(OBJECT),
    sizeof(NV_INDEX),
    sizeof(SESSION),
    sizeof(PCR),
    IMPLEMENTATION_PCR,
    COMMAND_COUNT,
};

// Where the state says how the TPM was left and what its clock showed.
const UINT32 guesthouse_tpm_orderly_at = NV_PERSISTENT_DATA + offsetof(PERSISTENT_DATA, orderlyState);
const UINT32 guesthouse_tpm_clock_at = NV_ORDERLY_DATA + offsetof(ORDERLY_DATA, clock);
