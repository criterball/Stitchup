package com.stitchup.editor

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

/**
 * Replaces the MainActivity that `tauri android init` generates.
 *
 * Android 15+ draws every app behind the status bar and the navigation strip.
 * The content is padded by those bars, the camera cutout and the on-screen
 * keyboard, so nothing of the app sits under them.
 *
 * Files: the picker is asked for documents that may also be written, so Save
 * works on the opened file, and the permission is kept for the recent files.
 */
class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
  }

  /** The dialog plugin uses GET_CONTENT, which only lets the app read the file. */
  @Deprecated("Deprecated in Java")
  override fun startActivityForResult(intent: Intent, requestCode: Int, options: Bundle?) {
    if (intent.action == Intent.ACTION_GET_CONTENT) {
      val open = Intent(intent).setAction(Intent.ACTION_OPEN_DOCUMENT)
      open.addFlags(
        Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
      )
      // Just try: asking first (resolveActivity) says "no" since Android 11.
      try {
        super.startActivityForResult(open, requestCode, options)
        return
      } catch (_: ActivityNotFoundException) {}
    }
    super.startActivityForResult(intent, requestCode, options)
  }

  @Deprecated("Deprecated in Java")
  override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
    if (resultCode == Activity.RESULT_OK && data != null) {
      val uris = listOfNotNull(data.data) + (0 until (data.clipData?.itemCount ?: 0)).mapNotNull { data.clipData?.getItemAt(it)?.uri }
      for (uri in uris.distinct()) {
        for (flag in listOf(Intent.FLAG_GRANT_READ_URI_PERMISSION, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)) {
          if (data.flags and flag == 0) continue
          // Not every storage app offers lasting permission; the file still opens now.
          try { contentResolver.takePersistableUriPermission(uri, flag) } catch (_: SecurityException) {}
        }
      }
    }
    super.onActivityResult(requestCode, resultCode, data)
  }

  override fun onWebViewCreate(webView: WebView) {
    webView.addJavascriptInterface(FileNames(), "StitchupAndroid")
  }

  /** The real name of a picked file: its content:// address often has none. */
  inner class FileNames {
    @JavascriptInterface
    fun name(uri: String): String = try {
      contentResolver.query(Uri.parse(uri), arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
        if (it.moveToFirst()) it.getString(0) else null
      } ?: ""
    } catch (_: Exception) { "" }
  }

  override fun onContentChanged() {
    super.onContentChanged()
    val content = findViewById<View>(android.R.id.content) ?: return
    // Behind the bars: dark or light like the system, which also picks the colour of the clock and icons.
    val night = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    content.setBackgroundColor(if (night) Color.BLACK else Color.WHITE)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime()
      )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      // Used up here: the web view must not make room a second time.
      WindowInsetsCompat.CONSUMED
    }
    ViewCompat.requestApplyInsets(content)
  }
}
