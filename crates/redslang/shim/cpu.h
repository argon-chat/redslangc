// Included by shim.cpp, alongside the JSON and diagnostics sinks.
class CpuTarget {
    using Type = slang::TypeReflection;
    using Kind = Type::Kind;
    using Layout = slang::TypeLayoutReflection;
    using Decl = slang::DeclReflection;

public:
    CpuTarget(slang::ISession* session, const rs_request& req, const Sink& sink)
        : session_(session), req_(req), sink_(sink) {}

    bool prepare(slang::ProgramLayout* layout) {
        if (!layout || !layout->getEntryPointCount())
            return error(nullptr, "select a compute entry point with --entry");
        abi_ = R"({"version":1,"pointerSize":8,"layoutSymbol":"redslang_v1_layout",)"
               R"("range":{"size":24,"start":0,"end":12,"unit":"workgroup"},)"
               R"("buffer":{"size":16,"data":0,"count":8},)"
               R"("texture":{"size":32,"data":0,"width":8,"height":12,"rowStride":16,"format":24},)"
               R"("matrixLayout":)";
        json_string(abi_, req_.matrix_layout == SLANG_MATRIX_LAYOUT_ROW_MAJOR ? "row-major" : "column-major");
        abi_ += R"(,"globals":)";
        std::string globals;
        if (!block(layout, "globals", globals)) return false;
        abi_ += R"(,"entryPoints":[)";
        for (unsigned i = 0; i < layout->getEntryPointCount(); ++i) {
            auto entry = layout->getEntryPointByIndex(i);
            auto function = entry->getFunction();
            std::string name = entry->getName();
            for (unsigned j = 0; j < i; ++j)
                if (name == layout->getEntryPointByIndex(j)->getName())
                    return error(function, "select each compute entry point just once");
            if (entry->getStage() != SLANG_STAGE_COMPUTE)
                return error(function, "only compute entry points are supported, select one with --entry");
            if (name.empty() || name.find_first_not_of(
                    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789") != std::string::npos)
                return error(function, "use an ASCII identifier for the compute entry point");
            std::string symbol = "redslang_v1_dispatch_" + name;
            SlangUInt group[3] = {};
            entry->getComputeThreadGroupSize(3, group);
            if (i) abi_ += ',';
            abi_ += R"({"name":)";
            json_string(abi_, name.c_str());
            abi_ += R"(,"symbol":)";
            json_string(abi_, symbol.c_str());
            abi_ += R"(,"threadGroupSize":[)" + std::to_string(group[0]) + "," +
                std::to_string(group[1]) + "," + std::to_string(group[2]) + R"(],"uniforms":)";
            std::string uniforms;
            if (!block(entry, "uniforms", uniforms)) return false;
            abi_ += '}';
            wrappers_ += "\nREDSLANG_EXPORT int32_t " + symbol +
                "(const uint32_t* range, const void* globals, const void* uniforms) {\n"
                "    if (!range) return 1;\n" + globals + uniforms +
                "    ComputeVaryingInput input = {};\n"
                "    memcpy(&input, range, sizeof(input));\n"
                "    " + entry->getNameOverride() +
                "(&input, const_cast<void*>(uniforms), const_cast<void*>(globals));\n"
                "    return 0;\n}\n";
        }
        abi_ += "]}";
        return true;
    }

    void emit(size_t index, slang::IBlob* code, slang::IBlob* reflection) {
        auto json = contents(reflection);
        auto end = json.rfind('}');
        json.replace(end, std::string::npos, ",\"cpp\":" + abi_ + "}\n");
        sink_.text(RS_REFLECTION, index, json);
        sink_.text(RS_CODE, index, contents(code) + wrappers_);
    }

private:
    static std::string contents(slang::IBlob* b) {
        std::string text(static_cast<const char*>(b->getBufferPointer()), b->getBufferSize());
        while (!text.empty() && text.back() == '\0') text.pop_back();
        return text;
    }

    static Decl* find(Decl* decl, const void* target) {
        if (!decl) return nullptr;
        if (decl->getKind() == Decl::Kind::Variable)
            return decl->asVariable() == target ? decl : nullptr;
        if (decl->getKind() == Decl::Kind::Func && decl->asFunction() == target) return decl;
        for (unsigned i = 0; i < decl->getChildrenCount(); ++i)
            if (auto match = find(decl->getChild(i), target)) return match;
        return nullptr;
    }

    bool error(const void* target, const std::string& message) {
        std::string location = std::string(req_.source_name) + "(1,1)";
        for (SlangInt i = 0; target && i < session_->getLoadedModuleCount(); ++i) {
            auto decl = find(session_->getLoadedModule(i)->getModuleReflection(), target);
            slang::SourceLocation at;
            if (decl && SLANG_SUCCEEDED(session_->getDeclSourceLocation(decl, &at)) && at.filePath) {
                location = std::string(at.filePath) + "(" + std::to_string(at.line) + "," +
                    std::to_string(at.column) + ")";
                break;
            }
        }
        sink_.text(RS_DIAGNOSTICS, 0, location + ": error: cpp: " + message + "\n");
        return false;
    }

    const char* data_error(Layout* layout, std::string* path = nullptr) {
        if (!layout) return "has no data layout";
        switch (layout->getKind()) {
        case Kind::Scalar:
        case Kind::Vector:
            break;
        case Kind::Matrix:
            if (layout->getMatrixLayoutMode() != req_.matrix_layout)
                return "does not match the selected matrix layout";
            break;
        case Kind::Array:
            if (auto reason = data_error(layout->getElementTypeLayout(), path)) return reason;
            break;
        case Kind::Struct:
            for (unsigned i = 0; i < layout->getFieldCount(); ++i) {
                auto field = layout->getFieldByIndex(i);
                size_t length = path ? path->size() : 0;
                if (path && field->getName()) *path += std::string(".") + field->getName();
                if (auto reason = data_error(field->getTypeLayout(), path)) return reason;
                if (path) path->resize(length);
            }
            break;
        case Kind::Resource:
        case Kind::SamplerState:
        case Kind::ConstantBuffer:
        case Kind::ParameterBlock:
            return "must be bound separately, resources cannot be nested in a data block";
        default:
            return "is not a scalar, vector, matrix, array or plain struct";
        }
        if (!layout->getSize() || layout->getSize() >= SLANG_UNKNOWN_SIZE)
            return "has no fixed nonzero size";
        return nullptr;
    }

    static unsigned texture_format(Type* type, SlangImageFormat format) {
        if (!type || (type->getKind() != Kind::Scalar && type->getKind() != Kind::Vector)) return 0;
        size_t lanes = type->getKind() == Kind::Vector ? type->getElementCount() : 1;
        if (lanes < 1 || lanes > 4) return 0;
        static constexpr SlangImageFormat formats[] = {
            SLANG_IMAGE_FORMAT_r32f, SLANG_IMAGE_FORMAT_rg32f, SLANG_IMAGE_FORMAT_unknown, SLANG_IMAGE_FORMAT_rgba32f,
            SLANG_IMAGE_FORMAT_r32i, SLANG_IMAGE_FORMAT_rg32i, SLANG_IMAGE_FORMAT_unknown, SLANG_IMAGE_FORMAT_rgba32i,
            SLANG_IMAGE_FORMAT_r32ui, SLANG_IMAGE_FORMAT_rg32ui, SLANG_IMAGE_FORMAT_unknown, SLANG_IMAGE_FORMAT_rgba32ui
        };
        unsigned id = static_cast<unsigned>(lanes);
        switch (type->getScalarType()) {
        case Type::Float32: break;
        case Type::Int32: id += 4; break;
        case Type::UInt32: id += 8; break;
        default: return 0;
        }
        return format == SLANG_IMAGE_FORMAT_unknown || formats[id - 1] == format ? id : 0;
    }

    bool parameter(slang::VariableLayoutReflection* p, const std::string& block, std::string& checks) {
        auto type = p->getTypeLayout();
        auto var = p->getVariable();
        std::string name = std::string("`") + p->getName() + "`";
        auto kind = type->getKind();
        if (kind == Kind::SamplerState)
            return error(var, name + " is a sampler, use Texture2D.Load or indexing instead");
        if (kind == Kind::Resource) {
            auto access = type->getResourceAccess();
            if (access != SLANG_RESOURCE_ACCESS_READ && access != SLANG_RESOURCE_ACCESS_READ_WRITE)
                return error(var, name + " requires a read-only or read-write resource");
            switch (type->getResourceShape()) {
            case SLANG_STRUCTURED_BUFFER:
                if (type->getSize() != 16) break;
                if (data_error(type->getElementTypeLayout()))
                    return error(var, name + " requires fixed-size elements with the selected matrix layout");
                abi_ += R"(,"kind":"structuredBuffer","stride":)" +
                    std::to_string(type->getElementTypeLayout()->getStride());
                return true;
            case SLANG_BYTE_ADDRESS_BUFFER:
                if (type->getSize() != 16) break;
                abi_ += R"(,"kind":"byteAddressBuffer")";
                return true;
            case SLANG_TEXTURE_2D: {
                auto format = texture_format(type->getResourceResultType(), p->getImageFormat());
                if (!format) return error(var, name + " needs a matching 32-bit float, int or uint texel format");
                auto bytes = ((format - 1) % 4 + 1) * 4;
                abi_ += R"(,"kind":"texture2D","format":)" + std::to_string(format) +
                    R"(,"pixelStride":)" + std::to_string(bytes);
                auto offset = std::to_string(p->getOffset());
                auto local = block + "Texture" + offset;
                checks += "    RedTexture " + local + ";\n"
                    "    if (!redBindTexture(" + block + "Block + " + offset + ", &" + local +
                    ", " + std::to_string(format) + ", " + std::to_string(bytes) + ")) return 2;\n";
                return true;
            }
            default: break;
            }
            return error(var, name + " is unsupported, use StructuredBuffer, ByteAddressBuffer or Texture2D");
        }
        if (kind == Kind::ConstantBuffer || kind == Kind::ParameterBlock) {
            std::string path = p->getName();
            if (type->getSize() != sizeof(void*))
                return error(var, name + " requires a pointer-sized block binding");
            if (auto reason = data_error(type->getElementTypeLayout(), &path))
                return error(var, "`" + path + "` " + reason);
            abi_ += kind == Kind::ParameterBlock ? R"(,"kind":"parameterBlock")"
                                                : R"(,"kind":"constantBuffer")";
            return true;
        }
        if (data_error(type))
            return error(var, name + " requires plain fixed-size data with the selected matrix layout");
        abi_ += R"(,"kind":"value")";
        return true;
    }

    template<typename Scope>
    bool block(Scope* scope, const std::string& name, std::string& checks) {
        size_t end = 0, alignment = 1;
        bool resources = false;
        abi_ += R"({"parameters":[)";
        for (unsigned i = 0; i < scope->getParameterCount(); ++i) {
            auto p = scope->getParameterByIndex(i);
            auto type = p->getTypeLayout();
            if (p->getSemanticName() && !type->getSize()) continue;
            if (end) abi_ += ',';
            abi_ += R"({"name":)";
            json_string(abi_, p->getName());
            abi_ += R"(,"offset":)" + std::to_string(p->getOffset()) +
                R"(,"size":)" + std::to_string(type->getSize());
            if (!parameter(p, name, checks)) return false;
            resources |= type->getKind() == Kind::Resource || type->getKind() == Kind::ConstantBuffer ||
                         type->getKind() == Kind::ParameterBlock;
            abi_ += '}';
            size_t next = p->getOffset() + type->getSize();
            if (next > end) end = next;
            size_t align = type->getAlignment();
            if (align > alignment) alignment = align;
        }
        size_t size = (end + alignment - 1) / alignment * alignment;
        abi_ += R"(],"size":)" + std::to_string(size) + R"(,"alignment":)" + std::to_string(alignment) + "}";
        if (resources) {
            auto local = name + "Block";
            auto bytes = std::to_string(size);
            std::string storage;
            if (size <= 16384) {
                storage = "    alignas(" + std::to_string(alignment) + ") char " +
                    local + "[" + bytes + "];\n";
            } else {
                storage = "    RedBlockStorage " + local + "Storage(" + bytes + ");\n"
                    "    char* " + local + " = " + local + "Storage.data;\n"
                    "    if (!" + local + ") return 3;\n";
            }
            checks.insert(0, storage +
                "    memcpy(" + local + ", " + name + ", " + bytes + ");\n"
                "    " + name + " = " + local + ";\n");
        }
        if (size) checks.insert(0, "    if (!" + name + ") return 1;\n");
        return true;
    }

    slang::ISession* session_;
    const rs_request& req_;
    const Sink& sink_;
    std::string abi_;
    std::string wrappers_;
};
