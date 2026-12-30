package com.openwhisper.android.proofread

import org.json.JSONObject

/** OpenProof's engine, built from apps/android/proofreader. It keeps its word lists and spend in [home]. */
class NativeProofreader(
    private val home: String,
    private val apiKey: () -> String?,
) : Proofreader {
    override fun check(text: String, packageName: String, knownOnly: Boolean): Proof {
        val key = apiKey() ?: return Proof(emptyList(), "Add your Gemini API key in OpenWhisper")
        return run(key, JSONObject().put("text", text).put("package", packageName).put("known_only", knownOnly))
    }

    override fun ignore(id: String) {
        run(apiKey() ?: return, JSONObject().put("ignore", id))
    }

    private fun run(key: String, request: JSONObject): Proof =
        parseProof(nativeRun(request.put("home", home).put("key", key).toString()))

    companion object {
        init {
            System.loadLibrary("openwhisper_proofreader")
        }

        @JvmStatic
        private external fun nativeRun(request: String): String
    }
}

internal fun parseProof(json: String): Proof {
    val proof = JSONObject(json)
    val fixes = proof.getJSONArray("fixes")
    return Proof(
        fixes = List(fixes.length()) { index ->
            val fix = fixes.getJSONObject(index)
            Fix(
                id = fix.getString("id"),
                start = fix.getInt("start"),
                end = fix.getInt("end"),
                original = fix.getString("original"),
                replacement = fix.getString("replacement"),
                message = fix.getString("message"),
            )
        },
        error = if (proof.isNull("error")) null else proof.getString("error"),
    )
}
