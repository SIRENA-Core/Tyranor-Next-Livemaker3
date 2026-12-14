package com.tyranor.next.livemaker;

import android.content.Context;
import android.content.res.Configuration;
import android.view.ContextThemeWrapper;
import java.util.IllformedLocaleException;
import java.util.Locale;

final class LiveMakerHostUi {
    private LiveMakerHostUi() {}

    static Context localized(Context context, String tag) {
        Locale locale = Locale.SIMPLIFIED_CHINESE;
        if (tag != null && !tag.isEmpty()) {
            try {
                locale = new Locale.Builder().setLanguageTag(tag).build();
            } catch (IllformedLocaleException error) {
                android.util.Log.w("TYN-LiveMaker", "Ignoring invalid LOCALE");
            }
        }
        Configuration configuration = new Configuration();
        configuration.setLocale(locale);
        ContextThemeWrapper localized = new ContextThemeWrapper(context, context.getTheme());
        localized.applyOverrideConfiguration(configuration);
        return localized;
    }

    static int message(LiveMakerLaunchRequest.Error error) {
        switch (error) {
            case INVALID_VERSION: return R.string.invalid_protocol;
            case UPDATE_REQUIRED: return R.string.update_required;
            case WRONG_ENGINE: return R.string.wrong_engine;
            case MISSING_DIRECTORY: return R.string.missing_directory;
            default: throw new AssertionError(error);
        }
    }
}
