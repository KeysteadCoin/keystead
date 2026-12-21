// A C interface over Ravencoin's KawPow reference (vendor/ravencoin), for
// Rust. Only plain copies here: every computation is the reference's own.

#include <crypto/ethash/include/ethash/progpow.hpp>
// Angle brackets: a quoted include would look in this file's own folder
// first, where an unhashed copy could shadow the vendored header.
#include <crypto/ethash/lib/ethash/ethash-internal.hpp>

#include <cstdint>
#include <cstring>

// progpow.cpp reads the header hash's 32-bit words natively, so its results
// are only the reference's on little-endian hosts (every target we build).
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error "KawPow's reference is only checked on little-endian hosts"
#endif

extern "C" {

// A light epoch context (the cache, about 16 MB at epoch 0), or null if it
// can't be allocated. Free with kstd_kawpow_context_free.
ethash_epoch_context* kstd_kawpow_context_new(int epoch_number)
{
    return ethash_create_epoch_context(epoch_number);
}

void kstd_kawpow_context_free(ethash_epoch_context* context)
{
    ethash_destroy_epoch_context(context);
}

int kstd_kawpow_context_epoch(const ethash_epoch_context* context)
{
    return context->epoch_number;
}

// The epoch's light cache (64-byte items) and the full dataset's size in
// 1024-bit items: what a GPU builds the dataset (DAG) from.
void kstd_kawpow_light_cache(const ethash_epoch_context* context, const uint8_t** data,
    int* num_items)
{
    *data = reinterpret_cast<const uint8_t*>(context->light_cache);
    *num_items = context->light_cache_num_items;
}

int kstd_kawpow_full_items(const ethash_epoch_context* context)
{
    return context->full_dataset_num_items;
}

// One 2048-bit dataset item, as progpow::hash looks it up: what a GPU's
// dataset is checked against.
void kstd_kawpow_dataset_item(const ethash_epoch_context* context, uint32_t index,
    uint8_t out[256])
{
    const auto item = ethash::calculate_dataset_item_2048(*context, index);
    std::memcpy(out, item.bytes, 256);
}

// progpow::hash: the mix and final hashes for a header hash and nonce at a
// block number, with the context of that block number's epoch.
void kstd_kawpow_hash(const ethash_epoch_context* context, int block_number,
    const uint8_t header_hash[32], uint64_t nonce, uint8_t mix_out[32], uint8_t final_out[32])
{
    ethash::hash256 header;
    std::memcpy(header.bytes, header_hash, 32);
    const auto result = progpow::hash(*context, block_number, header, nonce);
    std::memcpy(mix_out, result.mix_hash.bytes, 32);
    std::memcpy(final_out, result.final_hash.bytes, 32);
}

// progpow::hash_no_verify: the final hash from a claimed mix, without the
// epoch context (the cheap pre-check, multi-algo.md §3).
void kstd_kawpow_final(int block_number, const uint8_t header_hash[32], const uint8_t mix[32],
    uint64_t nonce, uint8_t final_out[32])
{
    ethash::hash256 header;
    ethash::hash256 mix_hash;
    std::memcpy(header.bytes, header_hash, 32);
    std::memcpy(mix_hash.bytes, mix, 32);
    const auto final_hash = progpow::hash_no_verify(block_number, header, mix_hash, nonce);
    std::memcpy(final_out, final_hash.bytes, 32);
}

}  // extern "C"
