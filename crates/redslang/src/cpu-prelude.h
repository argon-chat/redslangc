
#undef SLANG_PRELUDE_EXPORT
#define SLANG_PRELUDE_EXPORT static
#if defined(_WIN32)
#define REDSLANG_EXPORT extern "C" __declspec(dllexport)
#else
#define REDSLANG_EXPORT extern "C" __attribute__((visibility("default")))
#endif

struct RedTexture {
    void* data;
    uint32_t width, height;
    uint64_t rowStride;
    uint32_t format, reserved;
};

static_assert(sizeof(void*) == 8 && sizeof(RedTexture) == 32);
static_assert(sizeof(StructuredBuffer<float>) == 16 && sizeof(ComputeVaryingInput) == 24);

static bool redTextureValid(const void* block, size_t offset, uint32_t format, size_t pixelSize) {
    const RedTexture* t;
    memcpy(&t, static_cast<const char*>(block) + offset, sizeof(t));
    return t && t->data && t->format == format && t->width && t->height &&
        t->rowStride <= UINT64_MAX / t->height &&
        t->rowStride >= t->width * pixelSize && !(t->rowStride % 4) &&
        !(reinterpret_cast<uintptr_t>(t->data) % 4);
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
