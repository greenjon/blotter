package io.github.greenjon.blotter;

import android.app.NativeActivity;
import android.app.Presentation;
import android.content.Context;
import android.hardware.display.DisplayManager;
import android.os.Bundle;
import android.view.Display;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowManager;

/**
 * Blotter's activity: the native app (libblotter.so) plus the projector
 * output on a second display (HDMI, USB-C or wireless). The output is a
 * Presentation with a full-screen SurfaceView; its surface goes to the
 * native side, which draws the mapped picture on it.
 */
public class BlotterActivity extends NativeActivity {
    static {
        // Also loaded by NativeActivity; loading it here lets the JVM find
        // the native methods below.
        System.loadLibrary("blotter");
    }

    private DisplayManager displays;
    private Output output;

    private final DisplayManager.DisplayListener listener = new DisplayManager.DisplayListener() {
        @Override public void onDisplayAdded(int id) { update(); }
        @Override public void onDisplayRemoved(int id) { update(); }
        @Override public void onDisplayChanged(int id) { }
    };

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        displays = (DisplayManager) getSystemService(Context.DISPLAY_SERVICE);
        displays.registerDisplayListener(listener, null);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
    }

    @Override
    protected void onResume() {
        super.onResume();
        update();
    }

    @Override
    protected void onDestroy() {
        displays.unregisterDisplayListener(listener);
        if (output != null) {
            output.dismiss();
            output = null;
        }
        super.onDestroy();
    }

    /** Shows the output on the first presentation display, if any. */
    private void update() {
        Display[] candidates = displays.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION);
        Display target = candidates.length > 0 ? candidates[0] : null;
        if (output != null && (target == null || output.getDisplay().getDisplayId() != target.getDisplayId())) {
            output.dismiss();
            output = null;
        }
        if (output == null && target != null) {
            Output o = new Output(this, target);
            try {
                o.show();
                output = o;
            } catch (WindowManager.InvalidDisplayException e) {
                // The display went away meanwhile.
            }
        }
    }

    private static final class Output extends Presentation implements SurfaceHolder.Callback {
        Output(Context context, Display display) {
            super(context, display);
        }

        @Override
        protected void onCreate(Bundle state) {
            super.onCreate(state);
            SurfaceView view = new SurfaceView(getContext());
            view.getHolder().addCallback(this);
            view.setSystemUiVisibility(View.SYSTEM_UI_FLAG_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                    | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
            setContentView(view);
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }

        @Override public void surfaceCreated(SurfaceHolder holder) { }

        @Override
        public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
            nativeOutputSurface(holder.getSurface(), width, height, getDisplay().getName());
        }

        @Override
        public void surfaceDestroyed(SurfaceHolder holder) {
            nativeOutputSurfaceDestroyed();
        }
    }

    static native void nativeOutputSurface(Surface surface, int width, int height, String name);

    static native void nativeOutputSurfaceDestroyed();
}
