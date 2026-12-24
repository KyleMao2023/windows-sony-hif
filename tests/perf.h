#pragma once
#include <psapi.h>
#include <bcrypt.h>

// The peak is sampled before the test host allocates its own full-size copy.
static double peakMiB() {
    PROCESS_MEMORY_COUNTERS mem = {};
    if (!GetProcessMemoryInfo(GetCurrentProcess(), &mem, sizeof(mem))) return 0;
    return (double)mem.PeakWorkingSetSize / (1024.0 * 1024.0);
}

// Feed complete pixel buffers and metadata outside the timed interval.
class TestDigest {
    BCRYPT_ALG_HANDLE alg = nullptr;
    BCRYPT_HASH_HANDLE hash = nullptr;
public:
    TestDigest() {
        if (BCryptOpenAlgorithmProvider(&alg, BCRYPT_SHA256_ALGORITHM, nullptr, 0) ||
            BCryptCreateHash(alg, &hash, nullptr, 0, nullptr, 0, 0)) abort();
    }
    ~TestDigest() {
        BCryptDestroyHash(hash);
        BCryptCloseAlgorithmProvider(alg, 0);
    }
    void add(const BYTE* p, size_t n) {
        if (n && (n > MAXDWORD || BCryptHashData(hash, const_cast<BYTE*>(p), (ULONG)n, 0))) abort();
    }
    void print() {
        BYTE bytes[32];
        if (BCryptFinishHash(hash, bytes, sizeof(bytes), 0)) abort();
        printf(" sha256=");
        for (BYTE b : bytes) printf("%02x", b);
        printf("\n");
    }
};
