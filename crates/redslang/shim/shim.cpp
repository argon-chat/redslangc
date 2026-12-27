// A narrow C API over Slang's COM interfaces, so the vtable layouts are checked by a C++ compiler
// against the slang.h of the very build being linked. Mirrored by src/sys.rs.

#define SLANG_STATIC
#include "slang.h"
#include "slang-declarations.h"
#include "slang-com-ptr.h"
#include "slang-tag-version.h"

#include <atomic>
#include <cstdint>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <exception>
#include <string>
#include <unordered_map>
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
typedef uint8_t (*rs_cached_fn)(void* user, const char* path);
typedef uint8_t (*rs_keep_fn)(void* user, const char* diagnostics, size_t len);
typedef void (*rs_sink_fn)(void* user, uint32_t kind, size_t index, const void* data, size_t len);

enum : uint32_t {
    RS_DIAGNOSTICS = 0,
    RS_CODE = 1,
    RS_REFLECTION = 2,
    RS_MESSAGE = 3,
    RS_DECLARATIONS = 4,
    RS_ENTRY_POINT = 5,
    RS_MODULE = 6,
    RS_IR_PATH = 7,
    RS_IR = 8
};
enum : int32_t { RS_OK = 0, RS_COMPILE_FAILED = 1, RS_INVALID = 2, RS_SLANG_FAILED = 3 };

struct rs_target {
    int32_t format;
    const char* profile;
    uint8_t direct;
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
    uint8_t dynamic_dispatch;
    uint8_t declarations;
    uint8_t capture_ir;
    const char* const* interfaces;
    size_t interface_count;
    rs_read_fn read;
    // True for a module the caller answered with IR.
    rs_cached_fn cached;
    // Gets what checking the modules reported, and says whether the IR is of use with it.
    rs_keep_fn keep;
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

void json_string(std::string& out, const char* s, size_t len) {
    static const char hex[] = "0123456789abcdef";
    out += '"';
    for (size_t i = 0; i < len; ++i) {
        unsigned char c = static_cast<unsigned char>(s[i]);
        if (c == '"' || c == '\\') {
            out += '\\';
            out += static_cast<char>(c);
        } else if (c < 0x20) {
            out += "\\u00";
            out += hex[c >> 4];
            out += hex[c & 15];
        } else {
            out += static_cast<char>(c);
        }
    }
    out += '"';
}

void json_string(std::string& out, const char* s) { json_string(out, s ? s : "", s ? std::strlen(s) : 0); }

// Nine significant digits round-trip a float; the host's locale may write a decimal comma.
void json_float(std::string& out, float f) {
    if (!std::isfinite(f)) {
        out += "null";
        return;
    }
    char text[32];
    int n = std::snprintf(text, sizeof text, "%.9g", static_cast<double>(f));
    for (int i = 0; i < n; ++i) out += text[i] == ',' ? '.' : text[i];
}

// The declarations of a module a compile loaded, as JSON: each declaration's kind, name, where
// it is written, its user-defined attributes in the shape Slang's reflection JSON gives them, a
// variable's type, and which of the requested interfaces a struct conforms to.
class Declarations final : private slang::DeclarationSink {
public:
    Declarations(slang::ISession* session, slang::ProgramLayout* layout, const rs_request& req)
        : session_(session), layout_(layout) {
        for (size_t i = 0; layout && i < req.interface_count; ++i) {
            if (slang::TypeReflection* t = layout->findTypeByName(req.interfaces[i])) {
                interfaces_.push_back({req.interfaces[i], t});
            }
        }
    }

    std::string module(slang::IModule* module) {
        out_ = "{\"name\":";
        json_string(out_, module->getName());
        out_ += ",\"file\":";
        json_string(out_, module->getFilePath());
        out_ += ",\"declarations\":[";
        slang::extractDocumentation(module->getModuleReflection());
        first_ = true;
        children(module->getModuleReflection());
        out_ += "]}";
        return std::move(out_);
    }

private:
    struct Interface {
        const char* name;
        slang::TypeReflection* type;
    };

    static const char* kind_name(slang::DeclReflection::Kind kind) {
        using K = slang::DeclReflection::Kind;
        switch (kind) {
        case K::Struct: return "struct";
        case K::Interface: return "interface";
        case K::Extension: return "extension";
        case K::Func: return "func";
        case K::Module: return "module";
        case K::Generic: return "generic";
        case K::Variable: return "variable";
        case K::Namespace: return "namespace";
        case K::Enum: return "enum";
        default: return nullptr;
        }
    }

    void children(slang::DeclReflection* decl) {
        using K = slang::DeclReflection::Kind;
        if (decl && decl->getKind() == K::Generic) {
            auto generic = decl->asGeneric();
            auto inner = generic ? generic->getInnerDecl() : nullptr;
            if (inner && (kind_name(inner->getKind()) || slang::additionalDeclKind(inner))) {
                declaration(inner);
            }
        }
        list(decl);
    }

    void list(slang::DeclReflection* decl) {
        unsigned count = decl ? decl->getChildrenCount() : 0;
        for (unsigned i = 0; i < count; ++i) {
            slang::DeclReflection* child = decl->getChild(i);
            if (!child) continue;
            if (!kind_name(child->getKind()) && !slang::additionalDeclKind(child)) {
                if (is_included_file(decl, child)) list(child);
                continue;
            }
            declaration(child);
        }
    }

    // `__include` puts a file's declarations in a container of the module, named after the file
    // and without a source location.
    bool is_included_file(slang::DeclReflection* parent, slang::DeclReflection* child) {
        using K = slang::DeclReflection::Kind;
        slang::SourceLocation at;
        return parent->getKind() == K::Module && child->getKind() == K::Unsupported &&
               (SLANG_FAILED(session_->getDeclSourceLocation(child, &at)) || !at.filePath);
    }

    template <typename T>
    void attributes(T* owner) {
        unsigned count = owner ? owner->getUserAttributeCount() : 0;
        if (!count) return;
        out_ += ",\"userAttribs\":[";
        for (unsigned i = 0; i < count; ++i) {
            slang::UserAttribute* a = owner->getUserAttributeByIndex(i);
            if (i) out_ += ',';
            out_ += "{\"name\":";
            json_string(out_, a->getName());
            out_ += ",\"arguments\":[";
            for (uint32_t j = 0; j < a->getArgumentCount(); ++j) {
                if (j) out_ += ',';
                int n = 0;
                float f = 0;
                size_t len = 0;
                if (SLANG_SUCCEEDED(a->getArgumentValueInt(j, &n))) {
                    // Slang hands every integer back as an `int`.
                    slang::TypeReflection* type = a->getArgumentType(j);
                    bool unsigned_ = type && type->getScalarType() == slang::TypeReflection::ScalarType::UInt32;
                    out_ += unsigned_ ? std::to_string(static_cast<uint32_t>(n)) : std::to_string(n);
                } else if (SLANG_SUCCEEDED(a->getArgumentValueFloat(j, &f))) {
                    json_float(out_, f);
                } else if (const char* s = a->getArgumentValueString(j, &len)) {
                    json_string(out_, s, len);
                } else {
                    out_ += "null";
                }
            }
            out_ += "]}";
        }
        out_ += ']';
    }

    static std::string full_name(slang::TypeReflection* type) {
        ComPtr<slang::IBlob> name;
        if (!type || SLANG_FAILED(type->getFullName(name.writeRef())) || !name) return {};
        return {static_cast<const char*>(name->getBufferPointer()), name->getBufferSize()};
    }

    void conformances(slang::DeclReflection* decl) {
        out_ += ",\"conformances\":[";
        bool first = true;
        for (auto child : decl->getChildren()) {
            if (!child || child->getKind() != slang::DeclReflection::Kind::Inheritance) continue;
            auto base = child->getType();
            if (!base || base->getKind() != slang::TypeReflection::Kind::Interface) continue;
            if (!first) out_ += ',';
            first = false;
            json_string(out_, full_name(base).c_str());
        }
        out_ += ']';
    }

    static void type_info(std::string& out, slang::TypeReflection* type) {
        out += R"({"name":)";
        json_string(out, type ? type->getName() : nullptr);
        out += R"(,"fullName":)";
        json_string(out, full_name(type).c_str());
        out += '}';
    }

    void definition(const char* id, const char* digest) override {
        out_ += R"(,"id":)";
        json_string(out_, id);
        out_ += R"(,"digest":)";
        json_string(out_, digest);
    }

    void reference(const char* id) override {
        if (!references_.empty()) references_ += ',';
        json_string(references_, id);
    }

    void extensionTarget(const char* id) override {
        out_ += R"(,"extensionTarget":)";
        json_string(out_, id);
    }

    void documentation(const char* text) override {
        out_ += R"(,"documentation":)";
        json_string(out_, text);
    }

    void parameter(const char* mode, const char* expression) override {
        out_ += R"(,"direction":)";
        json_string(out_, mode);
        out_ += expression ? R"(,"hasDefault":true,"defaultExpression":)" : R"(,"hasDefault":false)";
        if (expression) json_string(out_, expression);
    }

    void genericParameter(const char* name, slang::TypeReflection* value) override {
        if (!parameters_.empty()) parameters_ += ',';
        parameters_ += R"({"name":)";
        json_string(parameters_, name);
        if (value) {
            parameters_ += R"(,"kind":"value","type":)";
            type_info(parameters_, value);
        } else {
            parameters_ += R"(,"kind":"type")";
        }
        parameters_ += '}';
    }

    void constraint(slang::TypeReflection* sub, slang::TypeReflection* sup,
                    bool optional, bool equality, bool where) override {
        if (!constraints_.empty()) constraints_ += ',';
        constraints_ += R"({"sub":)";
        type_info(constraints_, sub);
        constraints_ += R"(,"sup":)";
        type_info(constraints_, sup);
        constraints_ += optional ? R"(,"optional":true)" : R"(,"optional":false)";
        constraints_ += equality ? R"(,"relation":"==")" : R"(,"relation":":")";
        constraints_ += where ? R"(,"where":true})" : R"(,"where":false})";
    }

    std::string references_, parameters_, constraints_;

    void declaration(slang::DeclReflection* decl) {
        if (!first_) out_ += ',';
        first_ = false;
        using K = slang::DeclReflection::Kind;
        K kind = decl->getKind();
        out_ += "{\"kind\":\"";
        auto label = kind_name(kind);
        out_ += label ? label : slang::additionalDeclKind(decl);
        out_ += "\",\"name\":";
        if (kind == K::Extension)
            json_string(out_, full_name(decl->getType()).c_str());
        else
            json_string(out_, decl->getName());
        out_ += ",\"visibility\":";
        json_string(out_, decl->getVisibility());
        slang::SourceLocation at;
        if (SLANG_SUCCEEDED(session_->getDeclSourceLocation(decl, &at)) && at.filePath) {
            out_ += ",\"file\":";
            json_string(out_, at.filePath);
            out_ += ",\"line\":" + std::to_string(at.line) + ",\"column\":" + std::to_string(at.column);
        }
        references_.clear();
        parameters_.clear();
        constraints_.clear();
        slang::reflectDefinition(decl, *this);
        if (!references_.empty()) out_ += R"(,"references":[)" + references_ + "]";
        switch (kind) {
        case K::Generic:
            out_ += R"(,"genericParameters":[)" + parameters_ + R"(],"constraints":[)" + constraints_ + "]";
            break;
        case K::Func:
            attributes(decl->asFunction());
            out_ += R"(,"returnType":)";
            type_info(out_, decl->asFunction()->getReturnType());
            break;
        case K::Variable:
            attributes(decl->asVariable());
            if (auto name = full_name(decl->asVariable()->getType()); !name.empty()) {
                out_ += ",\"type\":";
                json_string(out_, name.c_str());
                out_ += R"(,"typeInfo":)";
                type_info(out_, decl->asVariable()->getType());
            }
            break;
        case K::Interface:
            attributes(decl->getType());
            break;
        case K::Extension:
            conformances(decl);
            break;
        case K::Struct: {
            conformances(decl);
            slang::TypeReflection* type = decl->getType();
            attributes(type);
            bool first = true;
            for (const Interface& i : interfaces_) {
                if (!type || !layout_->isSubType(type, i.type)) continue;
                out_ += first ? ",\"conforms\":[" : ",";
                first = false;
                json_string(out_, i.name);
            }
            if (!first) out_ += ']';
            break;
        }
        default:
            break;
        }
        // Flat preorder for the module cache. A null ends each child list.
        if (kind != K::Variable) out_ += ",\"children\":true";
        out_ += '}';
        if (kind != K::Variable) {
            children(decl);
            out_ += ",null";
        }
    }

    slang::ISession* session_;
    slang::ProgramLayout* layout_;
    std::vector<Interface> interfaces_;
    bool first_ = true;
    std::string out_;
};

// Check the complete loaded graph, even if the caller did not request declarations.
// A failed compile from cached IR is replayed from source to recover both locations.
bool check_conformances(slang::ISession* session, const Sink& sink) {
    using K = slang::DeclReflection::Kind;
    std::unordered_map<std::string, std::string> first;
    std::vector<slang::DeclReflection*> work;
    for (SlangInt i = 0; i < session->getLoadedModuleCount(); ++i)
        work.push_back(session->getLoadedModule(i)->getModuleReflection());
    bool valid = true;
    for (size_t i = 0; i < work.size(); ++i) {
        auto owner = work[i];
        if (!owner || owner->getKind() == K::Func) continue;
        if (owner->getKind() == K::Generic) {
            if (auto g = owner->asGeneric()) work.push_back(g->getInnerDecl());
            continue;
        }
        for (auto child : owner->getChildren()) {
            if (!child) continue;
            if (child->getKind() != K::Inheritance) {
                if (child->getChildrenCount() || child->getKind() == K::Generic)
                    work.push_back(child);
                continue;
            }
            if (owner->getKind() != K::Extension && owner->getKind() != K::Struct) continue;
            auto base = child->getType();
            if (!base || base->getKind() != slang::TypeReflection::Kind::Interface) continue;
            ComPtr<slang::IBlob> key;
            slang::conformanceKey(owner, child, key.writeRef());
            if (!key) continue;
            slang::SourceLocation at{};
            std::string location;
            if (SLANG_SUCCEEDED(session->getDeclSourceLocation(child, &at)) && at.filePath)
                location = std::string(at.filePath) + "(" + std::to_string(at.line) + "," +
                           std::to_string(at.column) + "): ";
            auto [previous, inserted] = first.emplace(
                std::string(static_cast<const char*>(key->getBufferPointer()), key->getBufferSize()), location);
            if (!inserted) {
                const char* name = base->getName();
                sink.text(RS_DIAGNOSTICS, 0, location +
                    "error 56118: duplicate interface conformance to " + (name ? name : "<interface>") + "\n" +
                    previous->second + "note: other conformance declared here\n");
                valid = false;
            }
        }
    }
    return valid;
}

#include "cpu.h"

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
    if (req.dynamic_dispatch) {
        options.push_back(int_option(slang::CompilerOptionName::ReportDynamicDispatchSites, 1));
    }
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

    const char* reported = diag ? static_cast<const char*>(diag->getBufferPointer()) : "";
    const bool keep = req.keep(req.read_user, reported, diag ? diag->getBufferSize() : 0);
    const bool capture = req.capture_ir && keep;
    std::unordered_map<std::string, std::string> modules;
    for (SlangInt i = 0; i < session->getLoadedModuleCount(); ++i) {
        auto loaded = session->getLoadedModule(i);
        // IModule::getName() is the import alias, even with an explicit module declaration.
        auto decl = loaded->getModuleReflection();
        const char* name = decl ? decl->getName() : nullptr;
        if (!name || !*name) continue;
        const char* path = loaded->getFilePath();
        if (req.dynamic_dispatch && !req.cached(req.read_user, path)) {
            // __include adds a locationless container with the file's declarations below it.
            auto record = [&](const char* file, size_t line, size_t column) {
                sink.text(RS_MODULE, line, std::string(file) + '\0' + name + '\0' + std::to_string(column));
            };
            record(path, 0, 0);
            std::vector<slang::DeclReflection*> work{decl};
            while (!work.empty()) {
                auto parent = work.back();
                work.pop_back();
                for (unsigned j = 0; j < parent->getChildrenCount(); ++j) {
                    auto child = parent->getChild(j);
                    slang::SourceLocation at;
                    if (SLANG_SUCCEEDED(session->getDeclSourceLocation(child, &at)) &&
                        at.filePath && at.line > 0 && at.column > 0) {
                        record(at.filePath, at.line, at.column);
                    }
                    if (child->getChildrenCount()) work.push_back(child);
                }
            }
        }
        auto [first, inserted] = modules.emplace(name, path);
        if (!inserted) {
            sink.text(RS_DIAGNOSTICS, 0, std::string(path) + "(1,1): error: module '" + name +
                "' is declared in both " + first->second + " and " + path + "\n");
            return RS_COMPILE_FAILED;
        }
    }

    if (req.declarations) {
        diag.setNull();
        slang::ProgramLayout* layout = req.interface_count ? module->getLayout(0, diag.writeRef()) : nullptr;
        sink.blob(RS_DIAGNOSTICS, 0, diag);
        Declarations declarations(session, layout, req);
        for (SlangInt i = 0; i < session->getLoadedModuleCount(); ++i) {
            auto loaded = session->getLoadedModule(i);
            const char* path = loaded->getFilePath();
            std::string text = (path ? path : "") + std::string(1, '\0');
            // A module loaded from IR has no locations. The caller has its text from the compile that made the IR.
            if (!req.cached(req.read_user, path)) text += declarations.module(loaded);
            sink.text(RS_DECLARATIONS, i, text);
        }
    }

    if (!check_conformances(session, sink)) return RS_COMPILE_FAILED;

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

    ComPtr<slang::IComponentType> gpu, cpu;
    for (size_t i = 0; i < req.target_count; ++i) {
        bool cpp = targets[i].format == SLANG_CPP_SOURCE;
        auto& linked = cpp ? cpu : gpu;
        if (!linked) {
            std::vector<slang::IComponentType*> components{module};
            std::vector<ComPtr<slang::IComponentType>> renamed;
            for (auto& ep : entries) {
                if (!cpp) {
                    components.push_back(ep);
                    continue;
                }
                // Keep C++ reserved names (including main) and its helper symbols private.
                std::string name = "redslang_impl_" + std::to_string(renamed.size());
                auto& impl = renamed.emplace_back();
                r = ep->renameEntryPoint(name.c_str(), impl.writeRef());
                if (SLANG_FAILED(r) || !impl) return RS_COMPILE_FAILED;
                components.push_back(impl);
            }
            ComPtr<slang::IComponentType> composite;
            diag.setNull();
            r = session->createCompositeComponentType(
                components.data(), static_cast<SlangInt>(components.size()), composite.writeRef(),
                diag.writeRef());
            sink.blob(RS_DIAGNOSTICS, 0, diag);
            if (SLANG_FAILED(r) || !composite) return RS_COMPILE_FAILED;

            diag.setNull();
            r = composite->link(linked.writeRef(), diag.writeRef());
            sink.blob(RS_DIAGNOSTICS, 0, diag);
            if (SLANG_FAILED(r) || !linked) return RS_COMPILE_FAILED;
        }
        CpuTarget target(session, req, sink);
        slang::ProgramLayout* layout = nullptr;
        if (cpp || req.reflection || req.targets[i].direct) {
            diag.setNull();
            layout = linked->getLayout(static_cast<SlangInt>(i), diag.writeRef());
            sink.blob(RS_DIAGNOSTICS, 0, diag);
            if (cpp && !target.prepare(layout)) return RS_COMPILE_FAILED;
        }
        ComPtr<slang::IBlob> code;
        diag.setNull();
        r = linked->getTargetCode(static_cast<SlangInt>(i), code.writeRef(), diag.writeRef());
        sink.blob(RS_DIAGNOSTICS, 0, diag);
        if (SLANG_FAILED(r) || !code) return RS_COMPILE_FAILED;
        if (layout && req.targets[i].direct && layout->getEntryPointCount() == 1) {
            auto entry = layout->getEntryPointByIndex(0);
            sink.text(RS_ENTRY_POINT, entry->getStage(), entry->getNameOverride());
        }
        ComPtr<slang::IBlob> json;
        if ((req.reflection || cpp) && layout) layout->toJson(json.writeRef());
        if (cpp) {
            if (!json) return RS_COMPILE_FAILED;
            target.emit(i, code, json);
        } else {
            sink.blob(RS_CODE, i, code);
            sink.blob(RS_REFLECTION, i, json);
        }
    }
    if (capture) {
        for (SlangInt i = 0; i < session->getLoadedModuleCount(); ++i) {
            auto imported = session->getLoadedModule(i);
            if (imported == module) continue;
            if (req.cached(req.read_user, imported->getFilePath())) continue;
            std::string path = imported->getFilePath();
            if (path.size() < 6 || path.compare(path.size() - 6, 6, ".slang") != 0) continue;
            ComPtr<ISlangBlob> ir;
            if (SLANG_SUCCEEDED(imported->serialize(ir.writeRef())) && ir && ir->getBufferSize()) {
                sink.text(RS_IR_PATH, i, path);
                sink.blob(RS_IR, i, ir);
            }
        }
    }
    return RS_OK;
}

}  // namespace

extern "C" {

const char* rs_slang_version(void) { return REDSLANG_SLANG_BUILD; }

int32_t rs_global_session_create(void** out, const char* cpu_prelude) {
    *out = nullptr;
    try {
        SlangGlobalSessionDesc desc;
        ComPtr<slang::IGlobalSession> global;
        SlangResult r = slang_createGlobalSession2(&desc, global.writeRef());
        if (SLANG_FAILED(r) || !global) return r < 0 ? r : SLANG_FAIL;
        ComPtr<slang::IBlob> prelude;
        global->getLanguagePrelude(SLANG_SOURCE_LANGUAGE_CPP, prelude.writeRef());
        if (!prelude || !prelude->getBufferSize()) return SLANG_FAIL;
        std::string text(static_cast<const char*>(prelude->getBufferPointer()), prelude->getBufferSize());
        text += cpu_prelude;
        global->setLanguagePrelude(SLANG_SOURCE_LANGUAGE_CPP, text.c_str());
        *out = global.detach();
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
