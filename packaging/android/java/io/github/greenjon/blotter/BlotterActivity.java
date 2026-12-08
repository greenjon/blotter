package io.github.greenjon.blotter;

import android.Manifest;
import android.app.NativeActivity;
import android.app.Presentation;
import android.content.ActivityNotFoundException;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.hardware.display.DisplayManager;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.util.Log;
import android.view.Display;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowManager;
import android.widget.Toast;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Blotter's activity: the native app (libblotter.so) plus the projector
 * output on a second display (HDMI, USB-C or wireless). The output is a
 * Presentation with a full-screen SurfaceView; its surface goes to the
 * native side, which draws the mapped picture on it.
 *
 * It also runs the system file picker for the native side. Projects stay
 * where the user keeps them, as content URIs the native side reads and
 * writes through {@link #openUri}. Images and videos are copied into the
 * app's own storage, so a show never depends on a file or a permission
 * that can go away.
 */
public class BlotterActivity extends NativeActivity {
    static {
        // Also loaded by NativeActivity; loading it here lets the JVM find
        // the native methods below.
        System.loadLibrary("blotter");
    }

    private static final String TAG = "blotter";

    // Requests from the native side; keep in step with android.rs.
    private static final int OPEN_PROJECT = 0;
    private static final int SAVE_PROJECT = 1;
    private static final int IMAGE = 2;
    private static final int VIDEO = 3;
    /** Added to a request to make its activity request code. */
    private static final int REQUEST_BASE = 0x3b10;
    private static final int CAMERA_REQUEST = 0x3b20;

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

    /** Full screen: the status and navigation bars cover the editor's edges. */
    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                    | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                    | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        }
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

    /** Shows the system picker; the answer goes to nativeFileChosen. */
    public void pickFile(final int request, final String suggestedName) {
        runOnUiThread(() -> {
            Intent intent;
            if (request == SAVE_PROJECT) {
                intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                intent.setType("application/octet-stream");
                intent.putExtra(Intent.EXTRA_TITLE, suggestedName);
            } else {
                intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.setType(request == IMAGE ? "image/*" : request == VIDEO ? "video/*" : "*/*");
            }
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            if (request == OPEN_PROJECT || request == SAVE_PROJECT) {
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                        | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
            }
            try {
                startActivityForResult(intent, REQUEST_BASE + request);
            } catch (ActivityNotFoundException e) {
                nativeFileChosen(request, null, "This device has no file picker");
            }
        });
    }

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        int request = code - REQUEST_BASE;
        if (request < OPEN_PROJECT || request > VIDEO) {
            super.onActivityResult(code, result, data);
            return;
        }
        Uri uri = result == RESULT_OK && data != null ? data.getData() : null;
        if (uri == null) {
            nativeFileChosen(request, null, null);
        } else if (request == OPEN_PROJECT || request == SAVE_PROJECT) {
            // Keep access after a restart, for Save and the session.
            try {
                getContentResolver().takePersistableUriPermission(uri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            } catch (SecurityException e) {
                Log.w(TAG, "no lasting access to " + uri + ": " + e);
            }
            nativeFileChosen(request, uri.toString(), null);
        } else {
            copyIn(request, uri);
        }
    }

    /** Copies a chosen media file into app storage, off the UI thread. */
    private void copyIn(final int request, final Uri uri) {
        String name = displayName(uri);
        if (name == null || name.isEmpty()) {
            name = request == IMAGE ? "image" : "video";
        }
        final String safeName = name.replace('/', '_');
        final long size = size(uri);
        final File dir = new File(getFilesDir(), "media");
        if (size > 50_000_000) {
            Toast.makeText(this, "Copying " + safeName + "…", Toast.LENGTH_LONG).show();
        }
        new Thread(() -> {
            try {
                if (!dir.isDirectory() && !dir.mkdirs()) {
                    throw new IOException("cannot create " + dir);
                }
                File out = target(dir, safeName, size);
                if (!out.exists()) {
                    File tmp = new File(dir, "." + out.getName() + ".part");
                    try (InputStream in = getContentResolver().openInputStream(uri);
                         OutputStream o = new FileOutputStream(tmp)) {
                        if (in == null) {
                            throw new IOException("cannot read it");
                        }
                        byte[] buffer = new byte[1 << 16];
                        for (int n; (n = in.read(buffer)) > 0; ) {
                            o.write(buffer, 0, n);
                        }
                    }
                    if (!tmp.renameTo(out)) {
                        tmp.delete();
                        throw new IOException("cannot write " + out);
                    }
                }
                nativeFileChosen(request, out.getAbsolutePath(), null);
            } catch (IOException | SecurityException e) {
                nativeFileChosen(request, null, "Could not copy " + safeName + ": " + e.getMessage());
            }
        }, "blotter-copy").start();
    }

    /**
     * Where a copy of the file goes: the same name if that is free or
     * already holds a copy (same size), else "name (2).ext" and so on.
     */
    private static File target(File dir, String name, long size) {
        int dot = name.lastIndexOf('.');
        String stem = dot > 0 ? name.substring(0, dot) : name;
        String ext = dot > 0 ? name.substring(dot) : "";
        for (int i = 1; ; i++) {
            File f = new File(dir, i == 1 ? name : stem + " (" + i + ")" + ext);
            if (!f.exists() || (size >= 0 && f.length() == size)) {
                return f;
            }
        }
    }

    private String displayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri,
                new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst() && !c.isNull(0)) {
                return c.getString(0);
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "no name for " + uri + ": " + e);
        }
        return null;
    }

    private long size(Uri uri) {
        try (Cursor c = getContentResolver().query(uri,
                new String[] {OpenableColumns.SIZE}, null, null, null)) {
            if (c != null && c.moveToFirst() && !c.isNull(0)) {
                return c.getLong(0);
            }
        } catch (RuntimeException e) {
            // Unknown size.
        }
        return -1;
    }

    /** For the native side: whether Blotter may use cameras. */
    public boolean hasCameraPermission() {
        return checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
    }

    /** For the native side: shows Android's prompt to allow the camera. */
    public void requestCameraPermission() {
        runOnUiThread(() -> requestPermissions(new String[] {Manifest.permission.CAMERA}, CAMERA_REQUEST));
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code == CAMERA_REQUEST) {
            nativePermissionsChanged();
        }
    }

    /** For the native side: a content URI's file name, or null. */
    public String uriName(String uri) {
        return displayName(Uri.parse(uri));
    }

    /**
     * For the native side: opens a content URI ("r" to read, "wt" to
     * replace) and hands over the file descriptor, or -1.
     */
    public int openUri(String uri, String mode) {
        try {
            ParcelFileDescriptor fd = getContentResolver().openFileDescriptor(Uri.parse(uri), mode);
            return fd == null ? -1 : fd.detachFd();
        } catch (IOException | RuntimeException e) {
            Log.w(TAG, "cannot open " + uri + ": " + e);
            return -1;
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

    /** A picker request finished: a path or URI, or null if cancelled or failed. */
    static native void nativeFileChosen(int request, String path, String error);

    /** A permission prompt was answered. */
    static native void nativePermissionsChanged();
}
