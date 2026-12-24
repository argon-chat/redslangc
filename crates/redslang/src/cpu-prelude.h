
#undef SLANG_FORCE_INLINE
#if defined(_MSC_VER)
#define SLANG_FORCE_INLINE __forceinline
#elif defined(__GNUC__) || defined(__clang__)
#define SLANG_FORCE_INLINE inline __attribute__((always_inline))
#else
#define SLANG_FORCE_INLINE inline
#endif
#undef SLANG_PRELUDE_EXPORT
#define SLANG_PRELUDE_EXPORT static SLANG_FORCE_INLINE
#if defined(_WIN32)
#define REDSLANG_EXPORT extern "C" __declspec(dllexport)
#else
#define REDSLANG_EXPORT extern "C" __attribute__((visibility("default")))
#endif

struct RedBlockStorage {
    char* data;
    explicit RedBlockStorage(size_t size) : data(static_cast<char*>(malloc(size))) {}
    RedBlockStorage(const RedBlockStorage&) = delete;
    RedBlockStorage& operator=(const RedBlockStorage&) = delete;
    ~RedBlockStorage() { free(data); }
};

struct RedTexture {
    void* data;
    uint32_t width, height;
    uint64_t rowStride;
    uint32_t format, reserved;
};

static_assert(sizeof(void*) == 8 && sizeof(RedTexture) == 32);
static_assert(sizeof(StructuredBuffer<float>) == 16 && sizeof(ComputeVaryingInput) == 24);

static bool redBindTexture(char* slot, RedTexture* local, uint32_t format, size_t pixelSize) {
    const RedTexture* t;
    memcpy(&t, slot, sizeof(t));
    if (!t) return false;
    memcpy(local, t, sizeof(*local));
    memcpy(slot, &local, sizeof(local));
    return local->data && local->format == format && local->width && local->height &&
        local->rowStride <= UINT64_MAX / local->height &&
        local->rowStride >= local->width * pixelSize && !(local->rowStride % 4) &&
        !(reinterpret_cast<uintptr_t>(local->data) % 4);
}

// Slang's default texture uses a virtual interface. Keep its one-pointer layout.
template<typename T>
struct RedTexture2D {
    const RedTexture* image;

    template<typename S>
    void GetDimensions(S* width, S* height) const {
        *width = S(image->width);
        *height = S(image->height);
    }
    template<typename S>
    void GetDimensions(uint32_t, S* width, S* height, S* levels) const {
        GetDimensions(width, height);
        *levels = S(1);
    }
    T& at(uint32_t x, uint32_t y) const {
        auto row = static_cast<char*>(image->data) + y * image->rowStride;
        return reinterpret_cast<T*>(row)[x];
    }
    template<typename S>
    T& operator[](const Vector<S, 2>& p) const { return at(p.x, p.y); }
    T Load(const int2& p) const { return at(p.x, p.y); }
    T Load(const int3& p) const { return p.z == 0 ? at(p.x, p.y) : T{}; }
    T Load(const int3& p, const int2& offset) const {
        return p.z == 0 ? at(p.x + offset.x, p.y + offset.y) : T{};
    }
};
#define Texture2D RedTexture2D
#define RWTexture2D RedTexture2D
