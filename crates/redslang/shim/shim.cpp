// A narrow C API over Slang's COM interfaces, so the vtable layouts are checked by a C++ compiler
// against the slang.h of the very build being linked. Mirrored by src/sys.rs.

#define SLANG_STATIC
#include "slang.h"
#include "slang-com-ptr.h"
#include "slang-tag-version.h"

#include <atomic>
#include <cstdint>
#include <cstring>
#include <exception>
#include <string>
#include <vector>

using Slang::ComPtr;

namespace {

constexpr bool same(const char* a, const char* b) {
    return *a == *b && (*a == '\0' || same(a + 1, b + 1));
}
static_assert(
    same(SLANG_TAG_VERSION, REDSLANG_SLANG_VERSION),
    "the Slang headers are not the version redslang is pinned to");

}  // namespace

extern "C" {

typedef int32_t (*rs_read_fn)(void* user, const char* path, const uint8_t** data, size_t* len);
typedef void (*rs_sink_fn)(void* user, uint32_t kind, size_t index, const void* data, size_t len);

enum : uint32_t { RS_DIAGNOSTICS = 0, RS_CODE = 1, RS_REFLECTION = 2, RS_MESSAGE = 3 };
enum : int32_t { RS_OK = 0, RS_COMPILE_FAILED = 1, RS_INVALID = 2, RS_SLANG_FAILED = 3 };

struct rs_target {
    int32_t format;
    const char* profile;
};

struct rs_entry_point {
    const char* name;
    uint32_t stage;
};

struct rs_request {
    const char* source_name;
    const char* module_name;
    const char* source;
    size_t source_len;
    const rs_target* targets;
    size_t target_count;
    const char* const* search_paths;
    size_t search_path_count;
    const char* const* macro_names;
    const char* const* macro_values;
    size_t macro_count;
    const rs_entry_point* entry_points;
    size_t entry_point_count;
    uint32_t matrix_layout;
    int32_t optimization;
    int32_t debug_info;
    uint8_t line_directives;
    uint8_t reflection;
    uint8_t warnings_as_errors;
    rs_read_fn read;
    void* read_user;
};

}  // extern "C"

namespace {

bool same_guid(const SlangUUID& a, const SlangUUID& b) {
    return std::memcmp(&a, &b, sizeof(SlangUUID)) == 0;
}

class Blob final : public ISlangBlob {
public:
    Blob(const uint8_t* data, size_t len) : bytes_(data, data + len) {}

    SLANG_NO_THROW SlangResult SLANG_MCALL queryInterface(SlangUUID const& guid, void** out) override {
        if (same_guid(guid, ISlangUnknown::getTypeGuid()) || same_guid(guid, ISlangBlob::getTypeGuid())) {
            addRef();
            *out = static_cast<ISlangBlob*>(this);
            return SLANG_OK;
        }
        *out = nullptr;
        return SLANG_E_NO_INTERFACE;
    }
    SLANG_NO_THROW uint32_t SLANG_MCALL addRef() override { return ++refs_; }
    SLANG_NO_THROW uint32_t SLANG_MCALL release() override {
        uint32_t left = --refs_;
        if (left == 0) delete this;
        return left;
    }
    SLANG_NO_THROW void const* SLANG_MCALL getBufferPointer() override { return bytes_.data(); }
    SLANG_NO_THROW size_t SLANG_MCALL getBufferSize() override { return bytes_.size(); }

private:
    std::atomic<uint32_t> refs_{1};
    std::vector<uint8_t> bytes_;
};

// Every load goes to Rust, which serves in-memory files first and the real disk otherwise.
class FileSystem final : public ISlangFileSystem {
public:
    FileSystem(rs_read_fn read, void* user) : read_(read), user_(user) {}

    // Slang may keep a reference past the compile; after this every load fails.
    void detach() {
        read_ = nullptr;
        user_ = nullptr;
    }

    SLANG_NO_THROW SlangResult SLANG_MCALL queryInterface(SlangUUID const& guid, void** out) override {
        void* self = castAs(guid);
        if (self) addRef();
        *out = self;
        return self ? SLANG_OK : SLANG_E_NO_INTERFACE;
    }
    SLANG_NO_THROW uint32_t SLANG_MCALL addRef() override { return ++refs_; }
    SLANG_NO_THROW uint32_t SLANG_MCALL release() override {
        uint32_t left = --refs_;
        if (left == 0) delete this;
        return left;
    }
    SLANG_NO_THROW void* SLANG_MCALL castAs(const SlangUUID& guid) override {
        if (same_guid(guid, ISlangUnknown::getTypeGuid()) ||
            same_guid(guid, ISlangCastable::getTypeGuid()) ||
            same_guid(guid, ISlangFileSystem::getTypeGuid())) {
            return static_cast<ISlangFileSystem*>(this);
        }
        return nullptr;
    }
    SLANG_NO_THROW SlangResult SLANG_MCALL loadFile(char const* path, ISlangBlob** out) override {
        *out = nullptr;
        const uint8_t* data = nullptr;
        size_t len = 0;
        if (!read_ || read_(user_, path, &data, &len) != 0) return SLANG_E_NOT_FOUND;
        try {
            *out = new Blob(data, len);
        } catch (...) {
            return SLANG_E_OUT_OF_MEMORY;
        }
        return SLANG_OK;
    }

private:
    std::atomic<uint32_t> refs_{1};
    rs_read_fn read_;
    void* user_;
};

struct Sink {
    rs_sink_fn fn;
    void* user;

    void text(uint32_t kind, size_t index, const std::string& s) const {
        fn(user, kind, index, s.data(), s.size());
    }
    void blob(uint32_t kind, size_t index, ISlangBlob* b) const {
        if (b && b->getBufferSize()) fn(user, kind, index, b->getBufferPointer(), b->getBufferSize());
    }
};

slang::CompilerOptionEntry int_option(slang::CompilerOptionName name, int32_t value) {
    slang::CompilerOptionEntry e;
    e.name = name;
    e.value.kind = slang::CompilerOptionValueKind::Int;
    e.value.intValue0 = value;
    return e;
}

int32_t compile(slang::IGlobalSession* global, const rs_request& req, const Sink& sink) {
    std::vector<slang::TargetDesc> targets(req.target_count);
    for (size_t i = 0; i < req.target_count; ++i) {
        slang::TargetDesc& t = targets[i];
        t.format = static_cast<SlangCompileTarget>(req.targets[i].format);
        if (req.targets[i].profile) {
            t.profile = global->findProfile(req.targets[i].profile);
            if (t.profile == SLANG_PROFILE_UNKNOWN) {
                sink.text(RS_MESSAGE, i, std::string("unknown profile `") + req.targets[i].profile + "`");
                return RS_INVALID;
            }
        }
        t.lineDirectiveMode =
            req.line_directives ? SLANG_LINE_DIRECTIVE_MODE_DEFAULT : SLANG_LINE_DIRECTIVE_MODE_NONE;
    }

    std::vector<slang::PreprocessorMacroDesc> macros(req.macro_count);
    for (size_t i = 0; i < req.macro_count; ++i) macros[i] = {req.macro_names[i], req.macro_values[i]};

    std::vector<slang::CompilerOptionEntry> options;
    options.push_back(int_option(slang::CompilerOptionName::Optimization, req.optimization));
    options.push_back(int_option(slang::CompilerOptionName::DebugInformation, req.debug_info));
    if (req.warnings_as_errors) {
        slang::CompilerOptionEntry e;
        e.name = slang::CompilerOptionName::WarningsAsErrors;
        e.value.kind = slang::CompilerOptionValueKind::String;
        e.value.stringValue0 = "all";
        options.push_back(e);
    }

    FileSystem* fs = new FileSystem(req.read, req.read_user);
    ComPtr<ISlangFileSystem> fs_ref;
    fs_ref.attach(fs);
    struct Detach {
        FileSystem* fs;
        ~Detach() { fs->detach(); }
    } detach{fs};

    slang::SessionDesc desc;
    desc.targets = targets.data();
    desc.targetCount = static_cast<SlangInt>(targets.size());
    desc.defaultMatrixLayoutMode = static_cast<SlangMatrixLayoutMode>(req.matrix_layout);
    desc.searchPaths = req.search_paths;
    desc.searchPathCount = static_cast<SlangInt>(req.search_path_count);
    desc.preprocessorMacros = macros.data();
    desc.preprocessorMacroCount = static_cast<SlangInt>(macros.size());
    desc.fileSystem = fs;
    desc.compilerOptionEntries = options.data();
    desc.compilerOptionEntryCount = static_cast<uint32_t>(options.size());

    ComPtr<slang::ISession> session;
    SlangResult r = global->createSession(desc, session.writeRef());
    if (SLANG_FAILED(r) || !session) {
        sink.text(RS_MESSAGE, 0, "IGlobalSession::createSession failed");
        return RS_SLANG_FAILED;
    }

    ComPtr<slang::IBlob> diag;
    // Borrowed: the session owns its modules.
    slang::IModule* module = slang_loadModuleFromSource(
        session, req.module_name, req.source_name, req.source, req.source_len, diag.writeRef());
    sink.blob(RS_DIAGNOSTICS, 0, diag);
    if (!module) return RS_COMPILE_FAILED;

    std::vector<ComPtr<slang::IEntryPoint>> entries;
    if (req.entry_point_count == 0) {
        SlangInt32 count = module->getDefinedEntryPointCount();
        for (SlangInt32 i = 0; i < count; ++i) {
            ComPtr<slang::IEntryPoint> ep;
            if (SLANG_SUCCEEDED(module->getDefinedEntryPoint(i, ep.writeRef())) && ep) entries.push_back(ep);
        }
    } else {
        for (size_t i = 0; i < req.entry_point_count; ++i) {
            const rs_entry_point& want = req.entry_points[i];
            ComPtr<slang::IEntryPoint> ep;
            if (want.stage == SLANG_STAGE_NONE) {
                r = module->findEntryPointByName(want.name, ep.writeRef());
            } else {
                diag.setNull();
                r = module->findAndCheckEntryPoint(
                    want.name, static_cast<SlangStage>(want.stage), ep.writeRef(), diag.writeRef());
                sink.blob(RS_DIAGNOSTICS, 0, diag);
            }
            if (SLANG_FAILED(r) || !ep) {
                sink.text(RS_MESSAGE, i, want.name);
                return RS_COMPILE_FAILED;
            }
            entries.push_back(ep);
        }
    }

    std::vector<slang::IComponentType*> components{module};
    for (auto& ep : entries) components.push_back(ep);
    ComPtr<slang::IComponentType> composite;
    diag.setNull();
    r = session->createCompositeComponentType(
        components.data(), static_cast<SlangInt>(components.size()), composite.writeRef(),
        diag.writeRef());
    sink.blob(RS_DIAGNOSTICS, 0, diag);
    if (SLANG_FAILED(r) || !composite) return RS_COMPILE_FAILED;

    ComPtr<slang::IComponentType> linked;
    diag.setNull();
    r = composite->link(linked.writeRef(), diag.writeRef());
    sink.blob(RS_DIAGNOSTICS, 0, diag);
    if (SLANG_FAILED(r) || !linked) return RS_COMPILE_FAILED;

    for (size_t i = 0; i < req.target_count; ++i) {
        ComPtr<slang::IBlob> code;
        diag.setNull();
        r = linked->getTargetCode(static_cast<SlangInt>(i), code.writeRef(), diag.writeRef());
        sink.blob(RS_DIAGNOSTICS, 0, diag);
        if (SLANG_FAILED(r) || !code) return RS_COMPILE_FAILED;
        sink.fn(sink.user, RS_CODE, i, code->getBufferPointer(), code->getBufferSize());

        if (req.reflection) {
            diag.setNull();
            slang::ProgramLayout* layout = linked->getLayout(static_cast<SlangInt>(i), diag.writeRef());
            sink.blob(RS_DIAGNOSTICS, 0, diag);
            ComPtr<slang::IBlob> json;
            if (layout && SLANG_SUCCEEDED(layout->toJson(json.writeRef())) && json) {
                sink.fn(sink.user, RS_REFLECTION, i, json->getBufferPointer(), json->getBufferSize());
            }
        }
    }
    return RS_OK;
}

}  // namespace

extern "C" {

const char* rs_slang_version(void) { return REDSLANG_SLANG_BUILD; }

int32_t rs_global_session_create(void** out) {
    *out = nullptr;
    try {
        SlangGlobalSessionDesc desc;
        slang::IGlobalSession* global = nullptr;
        SlangResult r = slang_createGlobalSession2(&desc, &global);
        if (SLANG_FAILED(r) || !global) return r < 0 ? r : SLANG_FAIL;
        *out = global;
        return SLANG_OK;
    } catch (...) {
        return SLANG_FAIL;
    }
}

void rs_global_session_release(void* global) {
    if (global) static_cast<slang::IGlobalSession*>(global)->release();
}

int32_t rs_compile(void* global, const rs_request* req, rs_sink_fn sink, void* sink_user) {
    Sink s{sink, sink_user};
    try {
        return compile(static_cast<slang::IGlobalSession*>(global), *req, s);
    } catch (const std::exception& e) {
        s.text(RS_MESSAGE, 0, std::string("Slang threw: ") + e.what());
    } catch (...) {
        s.text(RS_MESSAGE, 0, "Slang threw an exception");
    }
    return RS_SLANG_FAILED;
}

}  // extern "C"
