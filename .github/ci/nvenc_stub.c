/*
 * Test-only stand-in for nvEncodeAPI64.dll, the NVENC runtime that NVIDIA's
 * display driver installs into System32.
 *
 * nova_shim.dll imports nvEncodeAPI64.dll at load time, so on a machine with no
 * NVIDIA driver (every GitHub-hosted runner) Windows refuses to start anything
 * that links the shim, including the nova-server test executables
 * (STATUS_DLL_NOT_FOUND). The CI workflow builds this stub and puts it on PATH
 * for `cargo test` only. It is never packaged, uploaded or signed, and the
 * release binaries are built and verified without it.
 *
 * Both entry points answer NV_ENC_ERR_NO_ENCODE_DEVICE (1), exactly what the
 * real runtime reports on a machine with no NVENC-capable GPU, so code that
 * does reach NVENC fails the ordinary way instead of crashing.
 */
#include <stdint.h>

#define NV_ENC_ERR_NO_ENCODE_DEVICE 1

__declspec(dllexport) int NvEncodeAPIGetMaxSupportedVersion(uint32_t *version)
{
    if (version) *version = 0;
    return NV_ENC_ERR_NO_ENCODE_DEVICE;
}

__declspec(dllexport) int NvEncodeAPICreateInstance(void *function_list)
{
    (void)function_list;
    return NV_ENC_ERR_NO_ENCODE_DEVICE;
}
