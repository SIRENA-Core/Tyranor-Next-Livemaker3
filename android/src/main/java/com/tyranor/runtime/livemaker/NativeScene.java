package com.tyranor.runtime.livemaker;

final class NativeScene {
    static {
        System.loadLibrary("livemaker_android");
    }

    private NativeScene() {}

    // Folder and member names use standard UTF-8, including non-BMP characters.
    // UTF-8 JSON array of dialogue advances, choices, and text form actions.
    static native byte[] evaluate(byte[] folder, byte[] history);
    static native void clearSession();
    static native byte[] asset(byte[] folder, byte[] member);
    // Packed ARGB pixels after the width and height.
    // frame selects the display frame of a multi-frame GAL; 0 is the poster.
    static native int[] pixels(byte[] folder, byte[] member, int frame);
}
