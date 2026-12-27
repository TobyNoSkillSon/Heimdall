// Tier 1 (M5+ / Apple10): Metal 4.0 Neural Accelerator (NAX) matmul2d W8A16 kernels
// + M5 Max bandwidth-tuned 16B/lane (uint4) signed-centered Q8_64 decode GEMV kernels.
//
// Weight encoding (zero extra memory vs stock Q8_64):
//   q_s8 = int8_t(int(q_u8) - 128)        (i.e. q_u8 ^ 0x80)
//   ab_s8 = (scale, vmin + 128.0 * scale)
// Exact identity: q_s8 * scale + (vmin + 128*scale) == q_u8 * scale + vmin.
#include <metal_stdlib>
#include <metal_tensor>
#include <MetalPerformancePrimitives/MetalPerformancePrimitives.h>
using namespace metal;
using namespace mpp::tensor_ops;

struct Shape {
    uint k, n, rows, bits;
};

struct VocResShape {
    uint k, n, rows, bits, start_hop;
};

struct CondEosShape {
    uint k, n, step, bits;
};

inline float nax_gelu_approx(float v) {
    float z = abs(v) * 0.70710678118f;
    float t = 1.f / (1.f + 0.3275911f * z);
    float p =
        ((((1.061405429f * t - 1.453152027f) * t + 1.421413741f) * t - 0.284496736f) * t + 0.254829592f) * t;
    return 0.5f * v * (1.f + sign(v) * (1.f - p * exp(-z * z)));
}

// -----------------------------------------------------------------------------
// NAX GEMM 1: 64x64 Q8_64 (4 simdgroups = 128 threads, 2x2 grid of 32x32 NAX).
// Used for prefill QKV, output, down, and general M > 32 Q8 projections.
// -----------------------------------------------------------------------------
kernel void nax_matmul_64x64_q8(device half *x [[buffer(0)]],
                                device int8_t *w [[buffer(1)]],
                                device const half2 *ab [[buffer(2)]],
                                device const float *bias [[buffer(3)]],
                                device half *y [[buffer(4)]],
                                constant Shape &s [[buffer(10)]],
                                uint2 group [[threadgroup_position_in_grid]],
                                uint sgi [[simdgroup_index_in_threadgroup]],
                                uint tid [[thread_index_in_threadgroup]]) {
    const int M = int(s.rows), K = int(s.k), N = int(s.n);
    const uint ng = s.k >> 6u;
    const uint m_base = group.y * 64u;
    const uint n_base = group.x * 64u;
    const uint sg_m = (sgi >> 1u) * 32u;
    const uint sg_n = (sgi & 1u) * 32u;
    const int m0 = int(m_base + sg_m);
    const int n0 = int(n_base + sg_n);

    auto A = tensor<device half, dextents<int32_t, 2>, tensor_inline>(
        x, dextents<int32_t, 2>(K, M), array<int, 2>{1, K});
    auto B = tensor<device int8_t, dextents<int32_t, 2>, tensor_inline>(
        w, dextents<int32_t, 2>(K, N), array<int, 2>{1, K});

    constexpr auto desc = matmul2d_descriptor(
        32, 32, 64, false, true, false, matmul2d_descriptor::mode::multiply);
    matmul2d<desc, execution_simdgroup> op;
    auto accT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    auto tmpT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (accT.is_valid_element(i)) accT[i] = 0.0f;
    }

    threadgroup float x_sum[4][32];
    threadgroup half2 ab_tile[4][32];
    const uint lane = tid & 31u;
    const bool row_valid = (uint(m0) + lane) < s.rows;
    const bool col_valid = (uint(n0) + lane) < s.n;
    const bool sg_active = (m0 < M) && (n0 < N);

    if (sg_active) {
        for (uint g = 0; g < ng; ++g) {
            uint k = g << 6u;
            float s_row = 0.0f;
            if (row_valid) {
                device const half4 *xp = (device const half4 *)(x + (uint(m0) + lane) * s.k + k);
                float4 sum4 = float4(xp[0]) + float4(xp[1]) + float4(xp[2]) + float4(xp[3])
                            + float4(xp[4]) + float4(xp[5]) + float4(xp[6]) + float4(xp[7])
                            + float4(xp[8]) + float4(xp[9]) + float4(xp[10]) + float4(xp[11])
                            + float4(xp[12]) + float4(xp[13]) + float4(xp[14]) + float4(xp[15]);
                s_row = dot(sum4, float4(1.0f));
            }
            x_sum[sgi][lane] = s_row;
            ab_tile[sgi][lane] = col_valid ? ab[(uint(n0) + lane) * ng + g] : half2(0);
            simdgroup_barrier(mem_flags::mem_threadgroup);

            auto mA = A.slice(int(k), m0);
            auto mB = B.slice(int(k), n0);
            op.run(mA, mB, tmpT);
            #pragma unroll
            for (uint16_t i = 0; i < tmpT.get_capacity(); ++i) {
                if (!tmpT.is_valid_element(i)) continue;
                auto idx = tmpT.get_multidimensional_index(i);
                half2 aff = ab_tile[sgi][idx[0]];
                accT[i] += tmpT[i] * float(aff.x) + x_sum[sgi][idx[1]] * float(aff.y);
            }
            simdgroup_barrier(mem_flags::mem_threadgroup);
        }

        const bool has_bias = (s.bits & 256u) != 0u;
        #pragma unroll
        for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
            if (!accT.is_valid_element(i)) continue;
            auto idx = accT.get_multidimensional_index(i);
            int col = n0 + idx[0];
            int row = m0 + idx[1];
            if (col < N && row < M) {
                float v = accT[i] + (has_bias ? bias[col] : 0.0f);
                y[row * N + col] = half(v);
            }
        }
    }
}

// -----------------------------------------------------------------------------
// NAX GEMM 2: 32x32 Q8_64 (1 simdgroup = 32 threads, zero threadgroup_barrier).
// Used for M <= 32 (Vocos head, short prefill, speaker_proj).
// -----------------------------------------------------------------------------
kernel void nax_matmul_32x32_q8(device half *x [[buffer(0)]],
                                device int8_t *w [[buffer(1)]],
                                device const half2 *ab [[buffer(2)]],
                                device const float *bias [[buffer(3)]],
                                device half *y [[buffer(4)]],
                                constant Shape &s [[buffer(10)]],
                                uint2 group [[threadgroup_position_in_grid]],
                                uint tid [[thread_index_in_threadgroup]]) {
    const int M = int(s.rows), K = int(s.k), N = int(s.n);
    const uint ng = s.k >> 6u;
    const int m0 = int(group.y * 32u);
    const int n0 = int(group.x * 32u);

    auto A = tensor<device half, dextents<int32_t, 2>, tensor_inline>(
        x, dextents<int32_t, 2>(K, M), array<int, 2>{1, K});
    auto B = tensor<device int8_t, dextents<int32_t, 2>, tensor_inline>(
        w, dextents<int32_t, 2>(K, N), array<int, 2>{1, K});

    constexpr auto desc = matmul2d_descriptor(
        32, 32, 64, false, true, false, matmul2d_descriptor::mode::multiply);
    matmul2d<desc, execution_simdgroup> op;
    auto accT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    auto tmpT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (accT.is_valid_element(i)) accT[i] = 0.0f;
    }

    threadgroup float x_sum[32];
    threadgroup half2 ab_tile[32];
    const bool row_valid = (uint(m0) + tid) < s.rows;
    const bool col_valid = (uint(n0) + tid) < s.n;

    for (uint g = 0; g < ng; ++g) {
        uint k = g << 6u;
        float s_row = 0.0f;
        if (row_valid) {
            device const half4 *xp = (device const half4 *)(x + (uint(m0) + tid) * s.k + k);
            float4 sum4 = float4(xp[0]) + float4(xp[1]) + float4(xp[2]) + float4(xp[3])
                        + float4(xp[4]) + float4(xp[5]) + float4(xp[6]) + float4(xp[7])
                        + float4(xp[8]) + float4(xp[9]) + float4(xp[10]) + float4(xp[11])
                        + float4(xp[12]) + float4(xp[13]) + float4(xp[14]) + float4(xp[15]);
            s_row = dot(sum4, float4(1.0f));
        }
        x_sum[tid] = s_row;
        ab_tile[tid] = col_valid ? ab[(uint(n0) + tid) * ng + g] : half2(0);
        simdgroup_barrier(mem_flags::mem_threadgroup);

        auto mA = A.slice(int(k), m0);
        auto mB = B.slice(int(k), n0);
        op.run(mA, mB, tmpT);
        #pragma unroll
        for (uint16_t i = 0; i < tmpT.get_capacity(); ++i) {
            if (!tmpT.is_valid_element(i)) continue;
            auto idx = tmpT.get_multidimensional_index(i);
            half2 aff = ab_tile[idx[0]];
            accT[i] += tmpT[i] * float(aff.x) + x_sum[idx[1]] * float(aff.y);
        }
        simdgroup_barrier(mem_flags::mem_threadgroup);
    }

    const bool has_bias = (s.bits & 256u) != 0u;
    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (!accT.is_valid_element(i)) continue;
        auto idx = accT.get_multidimensional_index(i);
        int col = n0 + idx[0];
        int row = m0 + idx[1];
        if (col < N && row < M) {
            float v = accT[i] + (has_bias ? bias[col] : 0.0f);
            y[row * N + col] = half(v);
        }
    }
}

// -----------------------------------------------------------------------------
// NAX GEMM 3: Fused 64x64 Q8_64 prefill gate+up + SwiGLU (4 SGs = 128 threads).
// Each SG owns a 32x32 output tile and computes BOTH gate and up in registers,
// reusing mA and x_sum with ZERO epilogue threadgroup staging!
// -----------------------------------------------------------------------------
kernel void nax_matmul_64x64_q8_swiglu(device half *x [[buffer(0)]],
                                       device int8_t *w [[buffer(1)]],
                                       device const half2 *ab [[buffer(2)]],
                                       device half *y [[buffer(3)]],
                                       constant Shape &s [[buffer(10)]], // s.n = ff (half of 2*ff)
                                       uint2 group [[threadgroup_position_in_grid]],
                                       uint sgi [[simdgroup_index_in_threadgroup]],
                                       uint tid [[thread_index_in_threadgroup]]) {
    const int M = int(s.rows), K = int(s.k), FF = int(s.n);
    const uint ng = s.k >> 6u;
    const uint m_base = group.y * 64u;
    const uint n_base = group.x * 64u;
    const uint sg_m = (sgi >> 1u) * 32u;
    const uint sg_n = (sgi & 1u) * 32u;
    const int m0 = int(m_base + sg_m);
    const int n0 = int(n_base + sg_n);

    auto A = tensor<device half, dextents<int32_t, 2>, tensor_inline>(
        x, dextents<int32_t, 2>(K, M), array<int, 2>{1, K});
    auto B = tensor<device int8_t, dextents<int32_t, 2>, tensor_inline>(
        w, dextents<int32_t, 2>(K, FF * 2), array<int, 2>{1, K});

    constexpr auto desc = matmul2d_descriptor(
        32, 32, 64, false, true, false, matmul2d_descriptor::mode::multiply);
    matmul2d<desc, execution_simdgroup> op;
    auto accG = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    auto accU = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    auto tmpT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    #pragma unroll
    for (uint16_t i = 0; i < accG.get_capacity(); ++i) {
        if (accG.is_valid_element(i)) {
            accG[i] = 0.0f;
            accU[i] = 0.0f;
        }
    }

    threadgroup float x_sum[4][32];
    threadgroup half2 ab_g[4][32];
    threadgroup half2 ab_u[4][32];
    const uint lane = tid & 31u;
    const bool row_valid = (uint(m0) + lane) < s.rows;
    const bool col_valid = (uint(n0) + lane) < s.n;
    const bool sg_active = (m0 < M) && (n0 < FF);

    if (sg_active) {
        for (uint g = 0; g < ng; ++g) {
            uint k = g << 6u;
            float s_row = 0.0f;
            if (row_valid) {
                device const half4 *xp = (device const half4 *)(x + (uint(m0) + lane) * s.k + k);
                float4 sum4 = float4(xp[0]) + float4(xp[1]) + float4(xp[2]) + float4(xp[3])
                            + float4(xp[4]) + float4(xp[5]) + float4(xp[6]) + float4(xp[7])
                            + float4(xp[8]) + float4(xp[9]) + float4(xp[10]) + float4(xp[11])
                            + float4(xp[12]) + float4(xp[13]) + float4(xp[14]) + float4(xp[15]);
                s_row = dot(sum4, float4(1.0f));
            }
            x_sum[sgi][lane] = s_row;
            uint col = uint(n0) + lane;
            ab_g[sgi][lane] = col_valid ? ab[col * ng + g] : half2(0);
            ab_u[sgi][lane] = col_valid ? ab[(col + s.n) * ng + g] : half2(0);
            simdgroup_barrier(mem_flags::mem_threadgroup);

            auto mA = A.slice(int(k), m0);
            auto mBg = B.slice(int(k), n0);
            op.run(mA, mBg, tmpT);
            #pragma unroll
            for (uint16_t i = 0; i < tmpT.get_capacity(); ++i) {
                if (!tmpT.is_valid_element(i)) continue;
                auto idx = tmpT.get_multidimensional_index(i);
                half2 aff = ab_g[sgi][idx[0]];
                accG[i] += tmpT[i] * float(aff.x) + x_sum[sgi][idx[1]] * float(aff.y);
            }
            auto mBu = B.slice(int(k), FF + n0);
            op.run(mA, mBu, tmpT);
            #pragma unroll
            for (uint16_t i = 0; i < tmpT.get_capacity(); ++i) {
                if (!tmpT.is_valid_element(i)) continue;
                auto idx = tmpT.get_multidimensional_index(i);
                half2 aff = ab_u[sgi][idx[0]];
                accU[i] += tmpT[i] * float(aff.x) + x_sum[sgi][idx[1]] * float(aff.y);
            }
            simdgroup_barrier(mem_flags::mem_threadgroup);
        }

        #pragma unroll
        for (uint16_t i = 0; i < accG.get_capacity(); ++i) {
            if (!accG.is_valid_element(i)) continue;
            auto idx = accG.get_multidimensional_index(i);
            int col = n0 + idx[0];
            int row = m0 + idx[1];
            if (col < FF && row < M) {
                float gv = accG[i];
                float uv = accU[i];
                y[row * FF + col] = half((gv / (1.0f + exp(-gv))) * uv);
            }
        }
    }
}

// -----------------------------------------------------------------------------
// NAX GEMM 4: Fused Vocos 32x32 Q8_64 pwconv1 + bias + GELU (1 SG = 32 threads).
// 60 TGs for N=1920, M=32, zero threadgroup_barrier.
// -----------------------------------------------------------------------------
kernel void nax_matmul_32x32_q8_gelu(device half *x [[buffer(0)]],
                                     device int8_t *w [[buffer(1)]],
                                     device const half2 *ab [[buffer(2)]],
                                     device const float *bias [[buffer(3)]],
                                     device half *y [[buffer(4)]],
                                     constant Shape &s [[buffer(10)]],
                                     uint2 group [[threadgroup_position_in_grid]],
                                     uint tid [[thread_index_in_threadgroup]]) {
    const int M = int(s.rows), K = int(s.k), N = int(s.n);
    const uint ng = s.k >> 6u;
    const int m0 = int(group.y * 32u);
    const int n0 = int(group.x * 32u);

    auto A = tensor<device half, dextents<int32_t, 2>, tensor_inline>(
        x, dextents<int32_t, 2>(K, M), array<int, 2>{1, K});
    auto B = tensor<device int8_t, dextents<int32_t, 2>, tensor_inline>(
        w, dextents<int32_t, 2>(K, N), array<int, 2>{1, K});

    constexpr auto desc = matmul2d_descriptor(
        32, 32, 64, false, true, false, matmul2d_descriptor::mode::multiply);
    matmul2d<desc, execution_simdgroup> op;
    auto accT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    auto tmpT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (accT.is_valid_element(i)) accT[i] = 0.0f;
    }

    threadgroup float x_sum[32];
    threadgroup half2 ab_tile[32];
    const bool row_valid = (uint(m0) + tid) < s.rows;
    const bool col_valid = (uint(n0) + tid) < s.n;

    for (uint g = 0; g < ng; ++g) {
        uint k = g << 6u;
        float s_row = 0.0f;
        if (row_valid) {
            device const half4 *xp = (device const half4 *)(x + (uint(m0) + tid) * s.k + k);
            float4 sum4 = float4(xp[0]) + float4(xp[1]) + float4(xp[2]) + float4(xp[3])
                        + float4(xp[4]) + float4(xp[5]) + float4(xp[6]) + float4(xp[7])
                        + float4(xp[8]) + float4(xp[9]) + float4(xp[10]) + float4(xp[11])
                        + float4(xp[12]) + float4(xp[13]) + float4(xp[14]) + float4(xp[15]);
            s_row = dot(sum4, float4(1.0f));
        }
        x_sum[tid] = s_row;
        ab_tile[tid] = col_valid ? ab[(uint(n0) + tid) * ng + g] : half2(0);
        simdgroup_barrier(mem_flags::mem_threadgroup);

        auto mA = A.slice(int(k), m0);
        auto mB = B.slice(int(k), n0);
        op.run(mA, mB, tmpT);
        #pragma unroll
        for (uint16_t i = 0; i < tmpT.get_capacity(); ++i) {
            if (!tmpT.is_valid_element(i)) continue;
            auto idx = tmpT.get_multidimensional_index(i);
            half2 aff = ab_tile[idx[0]];
            accT[i] += tmpT[i] * float(aff.x) + x_sum[idx[1]] * float(aff.y);
        }
        simdgroup_barrier(mem_flags::mem_threadgroup);
    }

    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (!accT.is_valid_element(i)) continue;
        auto idx = accT.get_multidimensional_index(i);
        int col = n0 + idx[0];
        int row = m0 + idx[1];
        if (col < N && row < M) {
            y[row * N + col] = half(nax_gelu_approx(accT[i] + bias[col]));
        }
    }
}

// -----------------------------------------------------------------------------
// NAX GEMM 5: Fused Vocos 32x32 Q8_64 pwconv2 + bias + ring residual.
// Native 32x32 NAX tile with split-K across 2 simdgroups (64 threads) for K=1920!
// -----------------------------------------------------------------------------
kernel void nax_matmul_32x32_q8_res(device half *x [[buffer(0)]],
                                    device int8_t *w [[buffer(1)]],
                                    device const half2 *ab [[buffer(2)]],
                                    device const float *bias [[buffer(3)]],
                                    device half *y [[buffer(4)]],
                                    device const half *res_x [[buffer(5)]],
                                    device const float *gamma [[buffer(6)]],
                                    constant VocResShape &vs [[buffer(10)]],
                                    uint2 group [[threadgroup_position_in_grid]],
                                    uint sgi [[simdgroup_index_in_threadgroup]],
                                    uint tid [[thread_index_in_threadgroup]]) {
    const int M = int(vs.rows), K = int(vs.k), N = int(vs.n);
    const uint ng = vs.k >> 6u;
    const int m0 = int(group.y * 32u);
    const int n0 = int(group.x * 32u);
    const uint lane = tid & 31u;

    auto A = tensor<device half, dextents<int32_t, 2>, tensor_inline>(
        x, dextents<int32_t, 2>(K, M), array<int, 2>{1, K});
    auto B = tensor<device int8_t, dextents<int32_t, 2>, tensor_inline>(
        w, dextents<int32_t, 2>(K, N), array<int, 2>{1, K});

    constexpr auto desc = matmul2d_descriptor(
        32, 32, 64, false, true, false, matmul2d_descriptor::mode::multiply);
    matmul2d<desc, execution_simdgroup> op;
    auto accT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    auto tmpT = op.template get_destination_cooperative_tensor<decltype(A), decltype(B), float>();
    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (accT.is_valid_element(i)) accT[i] = 0.0f;
    }

    threadgroup float x_sum[2][32];
    threadgroup half2 ab_tile[2][32];
    const bool row_valid = (uint(m0) + lane) < vs.rows;
    const bool col_valid = (uint(n0) + lane) < vs.n;

    const uint g_start = (sgi == 0u) ? 0u : (ng >> 1u);
    const uint g_end = (sgi == 0u) ? (ng >> 1u) : ng;

    for (uint g = g_start; g < g_end; ++g) {
        uint k = g << 6u;
        float s_row = 0.0f;
        if (row_valid) {
            device const half4 *xp = (device const half4 *)(x + (uint(m0) + lane) * vs.k + k);
            float4 sum4 = float4(xp[0]) + float4(xp[1]) + float4(xp[2]) + float4(xp[3])
                        + float4(xp[4]) + float4(xp[5]) + float4(xp[6]) + float4(xp[7])
                        + float4(xp[8]) + float4(xp[9]) + float4(xp[10]) + float4(xp[11])
                        + float4(xp[12]) + float4(xp[13]) + float4(xp[14]) + float4(xp[15]);
            s_row = dot(sum4, float4(1.0f));
        }
        x_sum[sgi][lane] = s_row;
        ab_tile[sgi][lane] = col_valid ? ab[(uint(n0) + lane) * ng + g] : half2(0);
        simdgroup_barrier(mem_flags::mem_threadgroup);

        auto mA = A.slice(int(k), m0);
        auto mB = B.slice(int(k), n0);
        op.run(mA, mB, tmpT);
        #pragma unroll
        for (uint16_t i = 0; i < tmpT.get_capacity(); ++i) {
            if (!tmpT.is_valid_element(i)) continue;
            auto idx = tmpT.get_multidimensional_index(i);
            half2 aff = ab_tile[sgi][idx[0]];
            accT[i] += tmpT[i] * float(aff.x) + x_sum[sgi][idx[1]] * float(aff.y);
        }
        simdgroup_barrier(mem_flags::mem_threadgroup);
    }

    threadgroup float red[2][32 * 32];
    #pragma unroll
    for (uint16_t i = 0; i < accT.get_capacity(); ++i) {
        if (!accT.is_valid_element(i)) continue;
        auto idx = accT.get_multidimensional_index(i);
        red[sgi][idx[1] * 32 + idx[0]] = accT[i];
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    for (uint e = tid; e < 1024u; e += 64u) {
        int col = n0 + int(e & 31u);
        int row = m0 + int(e >> 5u);
        if (col < N && row < M) {
            float v = red[0][e] + red[1][e] + bias[col];
            uint ring_idx = ((vs.start_hop + uint(row)) & 255u) * 640u + uint(col);
            y[ring_idx] = half(float(res_x[ring_idx]) + gamma[col] * v);
        }
    }
}

// =============================================================================
// M5 Max Bandwidth-Tuned Signed-Centered Q8_64 GEMV Decode Kernels (16B/lane!)
// =============================================================================

inline void nax_load_rms_norm(device const half4 *x_in, device const half4 *delta,
                              device const float4 *post, device const float4 *weight,
                              device half4 *x_out, threadgroup half4 *x_norm,
                              threadgroup float *partial1, threadgroup float *partial2,
                              uint d, uint nthreads, bool has_res, bool write_x, uint tid) {
    uint d4 = d >> 2u;
    uint lane = tid & 31u, sg = tid >> 5u, nsg = nthreads >> 5u;
    bool active = tid < d4;
    bool has1 = (nthreads == 128u) && ((tid + 128u) < d4);
    float4 u0 = active ? float4((has_res ? delta : x_in)[tid]) : float4(0.f);
    float4 u1 = has1 ? float4((has_res ? delta : x_in)[tid + 128u]) : float4(0.f);
    float ss = simd_sum(dot(u0, u0) + (has1 ? dot(u1, u1) : 0.f));
    if (lane == 0) partial1[sg] = ss;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    float total = 0.f;
    for (uint i = 0; i < nsg; ++i) total += partial1[i];
    float inv = rsqrt(total / float(d) + 1e-6f);
    if (has_res) {
        if (active) {
            half4 a0 = x_in[tid] + half4(u0 * inv * post[tid]);
            if (write_x) x_out[tid] = a0;
            u0 = float4(a0);
        }
        if (has1) {
            half4 a1 = x_in[tid + 128u] + half4(u1 * inv * post[tid + 128u]);
            if (write_x) x_out[tid + 128u] = a1;
            u1 = float4(a1);
        }
        ss = simd_sum(dot(u0, u0) + (has1 ? dot(u1, u1) : 0.f));
        if (lane == 0) partial2[sg] = ss;
        threadgroup_barrier(mem_flags::mem_threadgroup);
        total = 0.f;
        for (uint i = 0; i < nsg; ++i) total += partial2[i];
        inv = rsqrt(total / float(d) + 1e-6f);
    }
    if (active) x_norm[tid] = half4(u0 * inv * weight[tid]);
    if (has1) x_norm[tid + 128u] = half4(u1 * inv * weight[tid + 128u]);
    threadgroup_barrier(mem_flags::mem_threadgroup);
}

// 16B/lane (uint4) signed-centered Q8_64 matvec: 2 rows/SG, 4 SGs/TG = 128 threads (8 rows/TG).
kernel void nax_q8_mv_2r_16b(device const half4 *x [[buffer(0)]],
                             device const uint4 *w [[buffer(1)]],
                             device const half2 *ab [[buffer(2)]],
                             device const float *bias [[buffer(3)]],
                             device half *y [[buffer(4)]],
                             constant Shape &s [[buffer(10)]],
                             uint2 group [[threadgroup_position_in_grid]],
                             uint tid [[thread_index_in_threadgroup]]) {
    uint row = group.x * 8u + (tid >> 5u) * 2u, lane = tid & 31u;
    uint k16 = s.k >> 4u;
    uint ng = s.k >> 6u;
    float2 sums = 0;
    uint xbase = group.y * (s.k >> 2u);
    for (uint i = lane; i < k16; i += 32u) {
        uint xidx = xbase + (i << 2u);
        float4 x0 = float4(x[xidx + 0]);
        float4 x1 = float4(x[xidx + 1]);
        float4 x2 = float4(x[xidx + 2]);
        float4 x3 = float4(x[xidx + 3]);
        float total = dot(x0 + x1 + x2 + x3, float4(1.0f));
        uint g = i >> 2u;
        uint4 qw0 = w[(row + 0) * k16 + i];
        uint4 qw1 = w[(row + 1) * k16 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float v0 = dot(x0, float4(as_type<char4>(qw0.x))) + dot(x1, float4(as_type<char4>(qw0.y)))
                 + dot(x2, float4(as_type<char4>(qw0.z))) + dot(x3, float4(as_type<char4>(qw0.w)));
        float v1 = dot(x0, float4(as_type<char4>(qw1.x))) + dot(x1, float4(as_type<char4>(qw1.y)))
                 + dot(x2, float4(as_type<char4>(qw1.z))) + dot(x3, float4(as_type<char4>(qw1.w)));
        sums.x += v0 * a0.x + total * a0.y;
        sums.y += v1 * a1.x + total * a1.y;
    }
    sums = simd_sum(sums);
    if (lane == 0u) {
        if (s.bits & 256u) sums += *(device const float2 *)(bias + row);
        *(device half2 *)(y + group.y * s.n + row) = half2(sums);
    }
}

// 16B/lane (uint4) signed-centered Q8_64 matvec: 1 row/SG, 4 SGs/TG = 128 threads (4 rows/TG).
kernel void nax_q8_mv_1r_16b(device const half4 *x [[buffer(0)]],
                             device const uint4 *w [[buffer(1)]],
                             device const half2 *ab [[buffer(2)]],
                             device const float *bias [[buffer(3)]],
                             device half *y [[buffer(4)]],
                             constant Shape &s [[buffer(10)]],
                             uint2 group [[threadgroup_position_in_grid]],
                             uint tid [[thread_index_in_threadgroup]]) {
    uint row = group.x * 4u + (tid >> 5u), lane = tid & 31u;
    if (row >= s.n) return;
    uint k16 = s.k >> 4u;
    uint ng = s.k >> 6u;
    float sum = 0;
    uint xbase = group.y * (s.k >> 2u);
    device const uint4 *wr = w + row * k16;
    device const half2 *abr = ab + row * ng;
    for (uint i = lane; i < k16; i += 32u) {
        uint xidx = xbase + (i << 2u);
        float4 x0 = float4(x[xidx + 0]);
        float4 x1 = float4(x[xidx + 1]);
        float4 x2 = float4(x[xidx + 2]);
        float4 x3 = float4(x[xidx + 3]);
        float total = dot(x0 + x1 + x2 + x3, float4(1.0f));
        uint4 qw = wr[i];
        float2 aff = float2(abr[i >> 2u]);
        float v = dot(x0, float4(as_type<char4>(qw.x))) + dot(x1, float4(as_type<char4>(qw.y)))
                + dot(x2, float4(as_type<char4>(qw.z))) + dot(x3, float4(as_type<char4>(qw.w)));
        sum += v * aff.x + total * aff.y;
    }
    sum = simd_sum(sum);
    if (lane == 0u) {
        if (s.bits & 256u) sum += bias[row];
        y[group.y * s.n + row] = half(sum);
    }
}

// 8B/lane (uint2) signed-centered Q8_64 matvec for small K (K == 640): 2 rows/SG, 8 rows/TG.
kernel void nax_q8_mv_2r_8b(device const half4 *x [[buffer(0)]],
                            device const uint2 *w [[buffer(1)]],
                            device const half2 *ab [[buffer(2)]],
                            device const float *bias [[buffer(3)]],
                            device half *y [[buffer(4)]],
                            constant Shape &s [[buffer(10)]],
                            uint2 group [[threadgroup_position_in_grid]],
                            uint tid [[thread_index_in_threadgroup]]) {
    uint row = group.x * 8u + (tid >> 5u) * 2u, lane = tid & 31u;
    uint k8 = s.k >> 3u;
    uint ng = s.k >> 6u;
    float2 sums = 0;
    uint xbase = group.y * (s.k >> 2u);
    for (uint i = lane; i < k8; i += 32u) {
        uint xidx = xbase + (i << 1u);
        float4 x0 = float4(x[xidx + 0]);
        float4 x1 = float4(x[xidx + 1]);
        float total = dot(x0 + x1, float4(1.0f));
        uint g = i >> 3u;
        uint2 qw0 = w[(row + 0) * k8 + i];
        uint2 qw1 = w[(row + 1) * k8 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float v0 = dot(x0, float4(as_type<char4>(qw0.x))) + dot(x1, float4(as_type<char4>(qw0.y)));
        float v1 = dot(x0, float4(as_type<char4>(qw1.x))) + dot(x1, float4(as_type<char4>(qw1.y)));
        sums.x += v0 * a0.x + total * a0.y;
        sums.y += v1 * a1.x + total * a1.y;
    }
    sums = simd_sum(sums);
    if (lane == 0u) {
        if (s.bits & 256u) sums += *(device const float2 *)(bias + row);
        *(device half2 *)(y + group.y * s.n + row) = half2(sums);
    }
}

// Fused RMSNorm (+ residual) + 16B/lane (uint4) quad-row signed-centered Q8_64 matvec:
// 4 rows/SG -> 32 rows/TG (256 threads) or 16 rows/TG (128 threads).
kernel void nax_q8_mv_rms_16b(device const half4 *x_in [[buffer(0)]],
                              device const half4 *delta [[buffer(1)]],
                              device const float4 *post [[buffer(2)]],
                              device const float4 *norm_w [[buffer(3)]],
                              device half4 *x_out [[buffer(4)]],
                              device const uint4 *w [[buffer(5)]],
                              device const half2 *ab [[buffer(6)]],
                              device half *y [[buffer(7)]],
                              constant Shape &s [[buffer(10)]],
                              uint group [[threadgroup_position_in_grid]],
                              uint tid [[thread_index_in_threadgroup]],
                              uint nthreads [[threads_per_threadgroup]]) {
    threadgroup half4 x_norm[256];
    threadgroup float partial1[8], partial2[8];
    nax_load_rms_norm(x_in, delta, post, norm_w, x_out, x_norm, partial1, partial2,
                      s.k, nthreads, (s.bits & 1u) != 0u, group == 0u, tid);
    uint rows_per_tg = (nthreads >> 5u) * 4u;
    uint row = group * rows_per_tg + (tid >> 5u) * 4u, lane = tid & 31u;
    uint k16 = s.k >> 4u;
    uint ng = s.k >> 6u;
    float4 sums = 0;
    for (uint i = lane; i < k16; i += 32u) {
        uint xidx = i << 2u;
        float4 x0 = float4(x_norm[xidx + 0]);
        float4 x1 = float4(x_norm[xidx + 1]);
        float4 x2 = float4(x_norm[xidx + 2]);
        float4 x3 = float4(x_norm[xidx + 3]);
        float total = dot(x0 + x1 + x2 + x3, float4(1.0f));
        uint g = i >> 2u;
        uint4 q0 = w[(row + 0) * k16 + i];
        uint4 q1 = w[(row + 1) * k16 + i];
        uint4 q2 = w[(row + 2) * k16 + i];
        uint4 q3 = w[(row + 3) * k16 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float2 a2 = float2(ab[(row + 2) * ng + g]);
        float2 a3 = float2(ab[(row + 3) * ng + g]);
        sums.x += (dot(x0, float4(as_type<char4>(q0.x))) + dot(x1, float4(as_type<char4>(q0.y)))
                 + dot(x2, float4(as_type<char4>(q0.z))) + dot(x3, float4(as_type<char4>(q0.w)))) * a0.x + total * a0.y;
        sums.y += (dot(x0, float4(as_type<char4>(q1.x))) + dot(x1, float4(as_type<char4>(q1.y)))
                 + dot(x2, float4(as_type<char4>(q1.z))) + dot(x3, float4(as_type<char4>(q1.w)))) * a1.x + total * a1.y;
        sums.z += (dot(x0, float4(as_type<char4>(q2.x))) + dot(x1, float4(as_type<char4>(q2.y)))
                 + dot(x2, float4(as_type<char4>(q2.z))) + dot(x3, float4(as_type<char4>(q2.w)))) * a2.x + total * a2.y;
        sums.w += (dot(x0, float4(as_type<char4>(q3.x))) + dot(x1, float4(as_type<char4>(q3.y)))
                 + dot(x2, float4(as_type<char4>(q3.z))) + dot(x3, float4(as_type<char4>(q3.w)))) * a3.x + total * a3.y;
    }
    sums = simd_sum(sums);
    if (lane == 0u) *(device half4 *)(y + row) = half4(sums);
}

// Fused RMSNorm (+ residual) + 8B/lane (uint2) quad-row signed-centered Q8_64 matvec for K=640.
kernel void nax_q8_mv_rms_8b(device const half4 *x_in [[buffer(0)]],
                             device const half4 *delta [[buffer(1)]],
                             device const float4 *post [[buffer(2)]],
                             device const float4 *norm_w [[buffer(3)]],
                             device half4 *x_out [[buffer(4)]],
                             device const uint2 *w [[buffer(5)]],
                             device const half2 *ab [[buffer(6)]],
                             device half *y [[buffer(7)]],
                             constant Shape &s [[buffer(10)]],
                             uint group [[threadgroup_position_in_grid]],
                             uint tid [[thread_index_in_threadgroup]],
                             uint nthreads [[threads_per_threadgroup]]) {
    threadgroup half4 x_norm[256];
    threadgroup float partial1[8], partial2[8];
    nax_load_rms_norm(x_in, delta, post, norm_w, x_out, x_norm, partial1, partial2,
                      s.k, nthreads, (s.bits & 1u) != 0u, group == 0u, tid);
    uint rows_per_tg = (nthreads >> 5u) * 4u;
    uint row = group * rows_per_tg + (tid >> 5u) * 4u, lane = tid & 31u;
    uint k8 = s.k >> 3u;
    uint ng = s.k >> 6u;
    float4 sums = 0;
    for (uint i = lane; i < k8; i += 32u) {
        uint xidx = i << 1u;
        float4 x0 = float4(x_norm[xidx + 0]);
        float4 x1 = float4(x_norm[xidx + 1]);
        float total = dot(x0 + x1, float4(1.0f));
        uint g = i >> 3u;
        uint2 q0 = w[(row + 0) * k8 + i];
        uint2 q1 = w[(row + 1) * k8 + i];
        uint2 q2 = w[(row + 2) * k8 + i];
        uint2 q3 = w[(row + 3) * k8 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float2 a2 = float2(ab[(row + 2) * ng + g]);
        float2 a3 = float2(ab[(row + 3) * ng + g]);
        sums.x += (dot(x0, float4(as_type<char4>(q0.x))) + dot(x1, float4(as_type<char4>(q0.y)))) * a0.x + total * a0.y;
        sums.y += (dot(x0, float4(as_type<char4>(q1.x))) + dot(x1, float4(as_type<char4>(q1.y)))) * a1.x + total * a1.y;
        sums.z += (dot(x0, float4(as_type<char4>(q2.x))) + dot(x1, float4(as_type<char4>(q2.y)))) * a2.x + total * a2.y;
        sums.w += (dot(x0, float4(as_type<char4>(q3.x))) + dot(x1, float4(as_type<char4>(q3.y)))) * a3.x + total * a3.y;
    }
    sums = simd_sum(sums);
    if (lane == 0u) *(device half4 *)(y + row) = half4(sums);
}

// Fused RMSNorm (+ residual) + 8B/lane (uint2) signed-centered Q8_64 gate+up + SwiGLU for K=640.
kernel void nax_q8_mv_swiglu_rms_8b(device const half4 *x_in [[buffer(0)]],
                                    device const half4 *delta [[buffer(1)]],
                                    device const float4 *post [[buffer(2)]],
                                    device const float4 *norm_w [[buffer(3)]],
                                    device half4 *x_out [[buffer(4)]],
                                    device const uint2 *w [[buffer(5)]],
                                    device const half2 *ab [[buffer(6)]],
                                    device half *y [[buffer(7)]],
                                    constant Shape &s [[buffer(10)]],
                                    uint group [[threadgroup_position_in_grid]],
                                    uint tid [[thread_index_in_threadgroup]],
                                    uint nthreads [[threads_per_threadgroup]]) {
    threadgroup half4 x_norm[256];
    threadgroup float partial1[8], partial2[8];
    nax_load_rms_norm(x_in, delta, post, norm_w, x_out, x_norm, partial1, partial2,
                      s.k, nthreads, true, group == 0u, tid);
    uint outs_per_tg = (nthreads >> 5u) * 2u;
    uint row = group * outs_per_tg + (tid >> 5u) * 2u, lane = tid & 31u;
    uint ff = s.n;
    uint k8 = s.k >> 3u;
    uint ng = s.k >> 6u;
    float4 sums = 0;
    for (uint i = lane; i < k8; i += 32u) {
        uint xidx = i << 1u;
        float4 x0 = float4(x_norm[xidx + 0]);
        float4 x1 = float4(x_norm[xidx + 1]);
        float total = dot(x0 + x1, float4(1.0f));
        uint g = i >> 3u;
        uint2 q0 = w[(row + 0) * k8 + i];
        uint2 q1 = w[(row + 1) * k8 + i];
        uint2 q2 = w[(row + ff + 0) * k8 + i];
        uint2 q3 = w[(row + ff + 1) * k8 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float2 a2 = float2(ab[(row + ff + 0) * ng + g]);
        float2 a3 = float2(ab[(row + ff + 1) * ng + g]);
        sums.x += (dot(x0, float4(as_type<char4>(q0.x))) + dot(x1, float4(as_type<char4>(q0.y)))) * a0.x + total * a0.y;
        sums.y += (dot(x0, float4(as_type<char4>(q1.x))) + dot(x1, float4(as_type<char4>(q1.y)))) * a1.x + total * a1.y;
        sums.z += (dot(x0, float4(as_type<char4>(q2.x))) + dot(x1, float4(as_type<char4>(q2.y)))) * a2.x + total * a2.y;
        sums.w += (dot(x0, float4(as_type<char4>(q3.x))) + dot(x1, float4(as_type<char4>(q3.y)))) * a3.x + total * a3.y;
    }
    sums = simd_sum(sums);
    if (lane == 0u) {
        float2 gv = sums.xy;
        float2 uv = sums.zw;
        *(device half2 *)(y + row) = half2((gv / (1.0f + exp(-gv))) * uv);
    }
}

// Fused RMSNorm (+ residual) + 16B/lane (uint4) signed-centered Q8_64 gate+up + SwiGLU:
// 2 pairs/SG -> 16 outputs/TG (256 threads) or 8 outputs/TG (128 threads).
kernel void nax_q8_mv_swiglu_rms_16b(device const half4 *x_in [[buffer(0)]],
                                     device const half4 *delta [[buffer(1)]],
                                     device const float4 *post [[buffer(2)]],
                                     device const float4 *norm_w [[buffer(3)]],
                                     device half4 *x_out [[buffer(4)]],
                                     device const uint4 *w [[buffer(5)]],
                                     device const half2 *ab [[buffer(6)]],
                                     device half *y [[buffer(7)]],
                                     constant Shape &s [[buffer(10)]],
                                     uint group [[threadgroup_position_in_grid]],
                                     uint tid [[thread_index_in_threadgroup]],
                                     uint nthreads [[threads_per_threadgroup]]) {
    threadgroup half4 x_norm[256];
    threadgroup float partial1[8], partial2[8];
    nax_load_rms_norm(x_in, delta, post, norm_w, x_out, x_norm, partial1, partial2,
                      s.k, nthreads, true, group == 0u, tid);
    uint outs_per_tg = (nthreads >> 5u) * 2u;
    uint row = group * outs_per_tg + (tid >> 5u) * 2u, lane = tid & 31u;
    uint ff = s.n;
    uint k16 = s.k >> 4u;
    uint ng = s.k >> 6u;
    float4 sums = 0; // (g0, g1, u0, u1)
    for (uint i = lane; i < k16; i += 32u) {
        uint xidx = i << 2u;
        float4 x0 = float4(x_norm[xidx + 0]);
        float4 x1 = float4(x_norm[xidx + 1]);
        float4 x2 = float4(x_norm[xidx + 2]);
        float4 x3 = float4(x_norm[xidx + 3]);
        float total = dot(x0 + x1 + x2 + x3, float4(1.0f));
        uint g = i >> 2u;
        uint4 q0 = w[(row + 0) * k16 + i];
        uint4 q1 = w[(row + 1) * k16 + i];
        uint4 q2 = w[(row + ff + 0) * k16 + i];
        uint4 q3 = w[(row + ff + 1) * k16 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float2 a2 = float2(ab[(row + ff + 0) * ng + g]);
        float2 a3 = float2(ab[(row + ff + 1) * ng + g]);
        sums.x += (dot(x0, float4(as_type<char4>(q0.x))) + dot(x1, float4(as_type<char4>(q0.y)))
                 + dot(x2, float4(as_type<char4>(q0.z))) + dot(x3, float4(as_type<char4>(q0.w)))) * a0.x + total * a0.y;
        sums.y += (dot(x0, float4(as_type<char4>(q1.x))) + dot(x1, float4(as_type<char4>(q1.y)))
                 + dot(x2, float4(as_type<char4>(q1.z))) + dot(x3, float4(as_type<char4>(q1.w)))) * a1.x + total * a1.y;
        sums.z += (dot(x0, float4(as_type<char4>(q2.x))) + dot(x1, float4(as_type<char4>(q2.y)))
                 + dot(x2, float4(as_type<char4>(q2.z))) + dot(x3, float4(as_type<char4>(q2.w)))) * a2.x + total * a2.y;
        sums.w += (dot(x0, float4(as_type<char4>(q3.x))) + dot(x1, float4(as_type<char4>(q3.y)))
                 + dot(x2, float4(as_type<char4>(q3.z))) + dot(x3, float4(as_type<char4>(q3.w)))) * a3.x + total * a3.y;
    }
    sums = simd_sum(sums);
    if (lane == 0u) {
        float2 gv = sums.xy;
        float2 uv = sums.zw;
        *(device half2 *)(y + row) = half2((gv / (1.0f + exp(-gv))) * uv);
    }
}

// Vectorized 16B/lane (uint4) small-M batched Q8_64 GEMV (2 <= rows <= 4):
// Used for Vocos up_proj (4x640 -> 4x5120). 128 threads (4 SGs), 2 rows/SG = 8 rows/TG.
kernel void nax_q8_mv_small_m_16b(device const half4 *x [[buffer(0)]],
                                  device const uint4 *w [[buffer(1)]],
                                  device const half2 *ab [[buffer(2)]],
                                  device const float *bias [[buffer(3)]],
                                  device half *y [[buffer(4)]],
                                  constant Shape &s [[buffer(10)]],
                                  uint group [[threadgroup_position_in_grid]],
                                  uint tid [[thread_index_in_threadgroup]]) {
    uint row = group * 8u + (tid >> 5u) * 2u, lane = tid & 31u;
    uint k16 = s.k >> 4u;
    uint k4 = s.k >> 2u;
    uint ng = s.k >> 6u;
    uint m = s.rows;
    float4 acc0 = 0, acc1 = 0;
    for (uint i = lane; i < k16; i += 32u) {
        uint g = i >> 2u;
        uint4 qw0 = w[(row + 0) * k16 + i];
        uint4 qw1 = w[(row + 1) * k16 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float4 w00 = float4(as_type<char4>(qw0.x)), w01 = float4(as_type<char4>(qw0.y));
        float4 w02 = float4(as_type<char4>(qw0.z)), w03 = float4(as_type<char4>(qw0.w));
        float4 w10 = float4(as_type<char4>(qw1.x)), w11 = float4(as_type<char4>(qw1.y));
        float4 w12 = float4(as_type<char4>(qw1.z)), w13 = float4(as_type<char4>(qw1.w));
        uint xoff = i << 2u;
        #pragma unroll
        for (uint r = 0; r < 4; ++r) {
            if (r >= m) break;
            float4 x0 = float4(x[r * k4 + xoff + 0]);
            float4 x1 = float4(x[r * k4 + xoff + 1]);
            float4 x2 = float4(x[r * k4 + xoff + 2]);
            float4 x3 = float4(x[r * k4 + xoff + 3]);
            float tot = dot(x0 + x1 + x2 + x3, float4(1.0f));
            acc0[r] += (dot(x0, w00) + dot(x1, w01) + dot(x2, w02) + dot(x3, w03)) * a0.x + tot * a0.y;
            acc1[r] += (dot(x0, w10) + dot(x1, w11) + dot(x2, w12) + dot(x3, w13)) * a1.x + tot * a1.y;
        }
    }
    acc0 = simd_sum(acc0);
    acc1 = simd_sum(acc1);
    if (lane == 0u) {
        float b0 = (s.bits & 256u) ? bias[row] : 0.0f;
        float b1 = (s.bits & 256u) ? bias[row + 1] : 0.0f;
        *(device half2 *)(y + 0 * s.n + row) = half2(acc0.x + b0, acc1.x + b1);
        *(device half2 *)(y + 1 * s.n + row) = half2(acc0.y + b0, acc1.y + b1);
        if (m > 2u) *(device half2 *)(y + 2 * s.n + row) = half2(acc0.z + b0, acc1.z + b1);
        if (m > 3u) *(device half2 *)(y + 3 * s.n + row) = half2(acc0.w + b0, acc1.w + b1);
    }
}

// Signed-centered 16B/lane (uint4) FlowNet Q8 matvec: 16-lane sub-simdgroup reduction!
// For K=768 -> k16=48 = exact 3 x 16 iterations (100% lane utilization, 16B coalesced loads!).
// 128 threads = 8 sub-simdgroups of 16 lanes, 2 rows/sub-SG = 16 rows/TG.
kernel void nax_flow_mv_q8_16b(device const float4 *x [[buffer(0)]],
                               device const uint4 *w [[buffer(1)]],
                               device const half2 *ab [[buffer(2)]],
                               device const float *bias [[buffer(3)]],
                               device float *y [[buffer(4)]],
                               constant Shape &s [[buffer(10)]],
                               uint group [[threadgroup_position_in_grid]],
                               uint tid [[thread_index_in_threadgroup]]) {
    uint sub = tid >> 4u;
    uint lane = tid & 15u;
    uint row = group * 16u + sub * 2u;
    if (row >= s.n) return;
    uint k16 = s.k >> 4u;
    bool gs16 = (s.bits & 2u) != 0u;
    uint ng = gs16 ? (s.k >> 4u) : (s.k >> 6u);
    float2 sums = 0;
    for (uint i = lane; i < k16; i += 16u) {
        uint xidx = i << 2u;
        float4 x0 = x[xidx + 0];
        float4 x1 = x[xidx + 1];
        float4 x2 = x[xidx + 2];
        float4 x3 = x[xidx + 3];
        float total = dot(x0 + x1 + x2 + x3, float4(1.0f));
        uint g = gs16 ? i : (i >> 2u);
        uint4 q0 = w[(row + 0) * k16 + i];
        uint4 q1 = w[(row + 1) * k16 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float v0 = dot(x0, float4(as_type<char4>(q0.x))) + dot(x1, float4(as_type<char4>(q0.y)))
                 + dot(x2, float4(as_type<char4>(q0.z))) + dot(x3, float4(as_type<char4>(q0.w)));
        float v1 = dot(x0, float4(as_type<char4>(q1.x))) + dot(x1, float4(as_type<char4>(q1.y)))
                 + dot(x2, float4(as_type<char4>(q1.z))) + dot(x3, float4(as_type<char4>(q1.w)));
        sums.x += v0 * a0.x + total * a0.y;
        sums.y += v1 * a1.x + total * a1.y;
    }
    sums += simd_shuffle_down(sums, 8);
    sums += simd_shuffle_down(sums, 4);
    sums += simd_shuffle_down(sums, 2);
    sums += simd_shuffle_down(sums, 1);
    if (lane == 0u) {
        sums += *(device const float2 *)(bias + row);
        if (s.bits & 1u) sums = sums / (1.0f + exp(-sums));
        *(device float2 *)(y + row) = sums;
    }
}

// Helper for FlowNet AdaLN (identical to flow.metal).
inline void nax_load_flow_norm_128(device const float4 *h_in, device const float4 *prev,
                                   device const float4 *mods, device const float4 *ln_w,
                                   device const float4 *ln_b, device float4 *h_out,
                                   threadgroup float4 *u_shared,
                                   threadgroup float *partial1, threadgroup float *partial2,
                                   uint block_idx, bool has_affine, bool write_h, uint tid) {
    constexpr uint width = 192u;
    uint off = block_idx * 3u * width;
    uint lane = tid & 31u, sg = tid >> 5u;
    bool has1 = (tid + 128u) < width;
    float4 a0 = h_in[tid];
    float4 a1 = has1 ? h_in[tid + 128u] : float4(0.f);
    if (block_idx > 0u) {
        a0 += prev[tid] * mods[off - width + tid];
        if (write_h) h_out[tid] = a0;
        if (has1) {
            a1 += prev[tid + 128u] * mods[off - width + tid + 128u];
            if (write_h) h_out[tid + 128u] = a1;
        }
    }
    float s = simd_sum(dot(a0, float4(1)) + (has1 ? dot(a1, float4(1)) : 0.f));
    if (lane == 0u) partial1[sg] = s;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    float mean = (partial1[0] + partial1[1] + partial1[2] + partial1[3]) / 768.f;
    float4 c0 = a0 - mean;
    float4 c1 = has1 ? (a1 - mean) : float4(0.f);
    float ss = simd_sum(dot(c0, c0) + dot(c1, c1));
    if (lane == 0u) partial2[sg] = ss;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    float inv = rsqrt((partial2[0] + partial2[1] + partial2[2] + partial2[3]) / 768.f + 1e-6f);
    float4 r0 = c0 * inv;
    if (has_affine) r0 = r0 * ln_w[tid] + ln_b[tid];
    u_shared[tid] = r0 * (1.f + mods[off + width + tid]) + mods[off + tid];
    if (has1) {
        float4 r1 = c1 * inv;
        if (has_affine) r1 = r1 * ln_w[tid + 128u] + ln_b[tid + 128u];
        u_shared[tid + 128u] = r1 * (1.f + mods[off + width + tid + 128u]) + mods[off + tid + 128u];
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
}

// Fused FlowNet AdaLN + 16B/lane signed-centered Q8 block up + SiLU (16-lane sub-SG, 16 rows/TG).
kernel void nax_flow_norm_mv_q8_silu_16b(device const float4 *h_in [[buffer(0)]],
                                         device const float4 *prev [[buffer(1)]],
                                         device const float4 *mods [[buffer(2)]],
                                         device const float4 *ln_w [[buffer(3)]],
                                         device const float4 *ln_b [[buffer(4)]],
                                         device float4 *h_out [[buffer(5)]],
                                         device const uint4 *w [[buffer(6)]],
                                         device const half2 *ab [[buffer(7)]],
                                         device const float *bias [[buffer(8)]],
                                         device float *y [[buffer(9)]],
                                         constant Shape &s [[buffer(10)]],
                                         uint group [[threadgroup_position_in_grid]],
                                         uint tid [[thread_index_in_threadgroup]]) {
    threadgroup float4 u_shared[192];
    threadgroup float partial1[4], partial2[4];
    nax_load_flow_norm_128(h_in, prev, mods, ln_w, ln_b, h_out, u_shared, partial1, partial2,
                           s.rows, true, group == 0u, tid);
    uint sub = tid >> 4u;
    uint lane = tid & 15u;
    uint row = group * 16u + sub * 2u;
    uint k16 = s.k >> 4u;
    bool gs16 = (s.bits & 2u) != 0u;
    uint ng = gs16 ? (s.k >> 4u) : (s.k >> 6u);
    float2 sums = 0;
    for (uint i = lane; i < k16; i += 16u) {
        uint xidx = i << 2u;
        float4 x0 = u_shared[xidx + 0];
        float4 x1 = u_shared[xidx + 1];
        float4 x2 = u_shared[xidx + 2];
        float4 x3 = u_shared[xidx + 3];
        float total = dot(x0 + x1 + x2 + x3, float4(1.0f));
        uint g = gs16 ? i : (i >> 2u);
        uint4 q0 = w[(row + 0) * k16 + i];
        uint4 q1 = w[(row + 1) * k16 + i];
        float2 a0 = float2(ab[(row + 0) * ng + g]);
        float2 a1 = float2(ab[(row + 1) * ng + g]);
        float v0 = dot(x0, float4(as_type<char4>(q0.x))) + dot(x1, float4(as_type<char4>(q0.y)))
                 + dot(x2, float4(as_type<char4>(q0.z))) + dot(x3, float4(as_type<char4>(q0.w)));
        float v1 = dot(x0, float4(as_type<char4>(q1.x))) + dot(x1, float4(as_type<char4>(q1.y)))
                 + dot(x2, float4(as_type<char4>(q1.z))) + dot(x3, float4(as_type<char4>(q1.w)));
        sums.x += v0 * a0.x + total * a0.y;
        sums.y += v1 * a1.x + total * a1.y;
    }
    sums += simd_shuffle_down(sums, 8);
    sums += simd_shuffle_down(sums, 4);
    sums += simd_shuffle_down(sums, 2);
    sums += simd_shuffle_down(sums, 1);
    if (lane == 0u) {
        sums += *(device const float2 *)(bias + row);
        sums = sums / (1.0f + exp(-sums));
        *(device float2 *)(y + row) = sums;
    }
}

// Signed-centered Q8 version of flow_cond_eos_act.
kernel void nax_flow_cond_eos_act(device const half4 *z [[buffer(0)]],
                                  device const uchar *cw [[buffer(1)]],
                                  device const half2 *cab [[buffer(2)]],
                                  device const float *cbias [[buffer(3)]],
                                  device const float *time_c [[buffer(4)]],
                                  device float *y [[buffer(5)]],
                                  device const float4 *ew [[buffer(6)]],
                                  device const float *ebias [[buffer(7)]],
                                  device float *eos [[buffer(8)]],
                                  constant CondEosShape &s [[buffer(10)]],
                                  uint group [[threadgroup_position_in_grid]],
                                  uint tid [[thread_index_in_threadgroup]]) {
    uint k4 = s.k / 4u;
    uint lane = tid % 32u;
    if (group == s.n / 8u) {
        if (tid >= 32u) return;
        float sum = 0;
        for (uint k = lane; k < k4; k += 32u) {
            sum += dot(float4(z[k]), ew[k]);
        }
        sum = simd_sum(sum);
        if (lane == 0u) eos[s.step] = sum + ebias[0];
        return;
    }
    uint row = group * 8u + (tid / 32u) * 4u;
    float4 sums = 0;
    if (s.bits == 16u) {
        device const half4 *hw = (device const half4 *)cw;
        for (uint k = lane; k < k4; k += 32u) {
            float4 zv = float4(z[k]);
            sums.x += dot(zv, float4(hw[(row + 0) * k4 + k]));
            sums.y += dot(zv, float4(hw[(row + 1) * k4 + k]));
            sums.z += dot(zv, float4(hw[(row + 2) * k4 + k]));
            sums.w += dot(zv, float4(hw[(row + 3) * k4 + k]));
        }
    } else {
        device const uint4 *qw = (device const uint4 *)cw;
        uint k16 = s.k >> 4u;
        uint ng = s.k >> 6u;
        for (uint i = lane; i < k16; i += 32u) {
            uint xidx = i << 2u;
            float4 z0 = float4(z[xidx + 0]);
            float4 z1 = float4(z[xidx + 1]);
            float4 z2 = float4(z[xidx + 2]);
            float4 z3 = float4(z[xidx + 3]);
            float total = dot(z0 + z1 + z2 + z3, float4(1.0f));
            uint g = i >> 2u;
            #pragma unroll
            for (uint r = 0; r < 4; ++r) {
                uint rr = row + r;
                uint4 q = qw[rr * k16 + i];
                float2 aff = float2(cab[rr * ng + g]);
                float v = dot(z0, float4(as_type<char4>(q.x)))
                        + dot(z1, float4(as_type<char4>(q.y)))
                        + dot(z2, float4(as_type<char4>(q.z)))
                        + dot(z3, float4(as_type<char4>(q.w)));
                sums[r] += v * aff.x + total * aff.y;
            }
        }
    }
    sums = simd_sum(sums);
    if (lane == 0u) {
        float4 v = sums + *(device const float4 *)(cbias + row) + *(device const float4 *)(time_c + row);
        *(device float4 *)(y + row) = v / (1.0f + exp(-v));
    }
}
