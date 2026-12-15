#include "opendal_secret.hpp"
#include "opendal_sections.hpp"
#include "rust.h"

#include "duckdb/common/exception.hpp"
#include "duckdb/main/database.hpp"
#include "duckdb/main/secret/secret.hpp"
#include "duckdb/main/secret/secret_manager.hpp"
#include "duckdb/common/types/value.hpp"

#include <vector>

namespace duckdb {

static void CopyMap(CreateSecretInput &input, KeyValueSecret &secret, const std::string &name,
                    const std::string &prefix, bool (*is_hidden)(const std::string &key) = nullptr) {
	auto it = input.options.find(name);
	if (it == input.options.end()) {
		return;
	}
	ForEachMapEntry(it->second, [&](const std::string &key, const std::string &value) {
		Identifier entry(prefix + key);
		secret.secret_map[entry] = Value(value);
		if (is_hidden && is_hidden(key)) {
			secret.redact_keys.insert(entry);
		}
	});
}

// OpenDAL does not mark which service keys are credentials, so `duckdb_secrets()` hides each `config` value.
// `root` stays visible because it is a folder path in every service.
static bool IsHiddenConfigKey(const std::string &key) {
	return key != "root";
}

static unique_ptr<BaseSecret> CreateOpenDalSecret(ClientContext &, CreateSecretInput &input) {
	auto secret = make_uniq<KeyValueSecret>(input.scope, input.type, input.provider, input.name);
	secret->secret_map[Identifier("__scheme")] = Value(input.type.GetIdentifierName());
	CopyMap(input, *secret, "config", "config.", IsHiddenConfigKey);
	for (auto &section : OpenDalSections()) {
		CopyMap(input, *secret, section.secret_parameter, section.OptionPrefix());
	}
	return std::move(secret);
}

// Register a generic secret function + type for one service scheme.
static void RegisterOneService(ExtensionLoader &loader, const std::string &scheme) {
	// Secret type. Guard against collision: a native/core extension (e.g.
	// httpfs) may already register a secret type with the same name (e.g. "s3").
	// RegisterSecretType throws InternalException ("already registered secret
	// type") on duplicates; swallow only that and let any other error surface.
	SecretType type;
	type.name = Identifier(scheme);
	type.deserializer = KeyValueSecret::Deserialize<KeyValueSecret>;
	type.default_provider = "config";
	try {
		loader.RegisterSecretType(type);
	} catch (const InternalException &e) {
		if (std::string(e.what()).find("already registered secret type") == std::string::npos) {
			throw;
		}
		// Type already registered by another extension — fine; we still register
		// our create function below with REPLACE_ON_CONFLICT.
	}

	// Create function.
	CreateSecretFunction fn;
	fn.secret_type = scheme;
	fn.provider = "config";
	fn.function = CreateOpenDalSecret;

	fn.named_parameters["config"] = SectionOptionsType();
	for (auto &section : OpenDalSections()) {
		fn.named_parameters[Identifier(section.secret_parameter)] = SectionOptionsType();
	}

	loader.GetDatabaseInstance().GetSecretManager().RegisterSecretFunction(std::move(fn),
	                                                                       OnCreateConflict::REPLACE_ON_CONFLICT);
}

void RegisterOpenDalSecrets(ExtensionLoader &loader) {
	OdError err = {};
	std::unique_ptr<OdSchemeList, void (*)(OdSchemeList *)> schemes(od_schemes(&err), od_schemes_free);
	if (!schemes) {
		std::string message = std::string(err.message);
		od_string_free(err.message);
		throw IOException("opendal: failed to enumerate registered schemes: " + message);
	}
	for (idx_t index = 0; index < od_schemes_len(schemes.get()); index++) {
		auto scheme = od_schemes_entry(schemes.get(), index);
		if (!scheme) {
			throw IOException("opendal: registered scheme entry is null");
		}
		RegisterOneService(loader, scheme);
	}
}

} // namespace duckdb
