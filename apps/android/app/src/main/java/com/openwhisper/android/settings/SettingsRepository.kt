package com.openwhisper.android.settings

import android.content.Context
import android.content.SharedPreferences
import com.openwhisper.android.BuildConfig

class SettingsRepository(context: Context) {
    private val preferences = context.applicationContext.getSharedPreferences("openwhisper_settings", 0)

    var demoMode: Boolean
        get() = preferences.getBoolean("demo_mode", BuildConfig.DEBUG)
        set(value) = preferences.edit().putBoolean("demo_mode", value).apply()

    /** Off until the user turns it on: it sends finished sentences to Gemini. */
    var proofreading: Boolean
        get() = preferences.getBoolean("proofreading", false)
        set(value) = preferences.edit().putBoolean("proofreading", value).apply()

    /** Android holds listeners weakly: keep [listener] for as long as it should be called. */
    fun onChange(listener: SharedPreferences.OnSharedPreferenceChangeListener) =
        preferences.registerOnSharedPreferenceChangeListener(listener)

    fun removeOnChange(listener: SharedPreferences.OnSharedPreferenceChangeListener) =
        preferences.unregisterOnSharedPreferenceChangeListener(listener)
}
