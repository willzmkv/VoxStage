package app.voxstage.player

import android.content.Context
import com.chaquo.python.Python
import dev.ffmpegkit_maintained.ytdlp.YtDlp
import org.json.JSONObject
import java.io.File

/** Runs on Rust workers. The dependency's CLI adapter discards extraction results;
 * call our Python module and exchange structured JSON instead of stdout. */
object YtDlpBridge {
  @Volatile private var appContext: Context? = null
  @Volatile private var initialized = false
  @JvmStatic fun attachContext(context: Context) { appContext = context.applicationContext }
  @JvmStatic fun notifyJob(payload: String): String {
    try {
      val job = JSONObject(payload)
      val finished = job.optString("stage") in listOf("done", "error", "missing")
      VoxStageMediaControls.updateJobNotification(job.optString("title"), job.optString("message"), finished)
    } catch (_: Exception) {}
    return "{}"
  }
  private fun copyAssetAtomically(context: Context, assetName: String, destination: File) {
    val temp = File(destination.parentFile, ".${destination.name}.tmp")
    context.assets.open(assetName).use { source ->
      temp.outputStream().use { source.copyTo(it) }
    }
    if (!temp.renameTo(destination)) {
      destination.delete()
      check(temp.renameTo(destination)) { "Não consegui atualizar $assetName." }
    }
  }
  private fun ensureSysPath(pythonPath: com.chaquo.python.PyObject, entry: String) {
    if (!pythonPath.callAttr("__contains__", entry).toBoolean()) {
      pythonPath.callAttr("insert", 0, entry)
    }
  }
  @Synchronized private fun ensureInitialized() {
    if (initialized) return
    val context = appContext ?: error("O motor de downloads ainda não foi iniciado.")
    YtDlp.init(context)
    val directory = File(context.filesDir, "voxstage-python")
    check(directory.isDirectory || directory.mkdirs()) { "Não consegui preparar o motor de downloads." }
    val ytDlpBundle = File(directory, "yt-dlp-runtime.zip")
    // Replace atomically on upgrade as the archive also contains the challenge solver.
    copyAssetAtomically(context, ytDlpBundle.name, ytDlpBundle)
    copyAssetAtomically(context, "voxstage_youtube.py", File(directory, "voxstage_youtube.py"))
    copyAssetAtomically(context, "youtube_support.py", File(directory, "youtube_support.py"))
    copyAssetAtomically(context, "cover_art.py", File(directory, "cover_art.py"))
    copyAssetAtomically(context, "library_archive.py", File(directory, "library_archive.py"))
    val pythonPath = Python.getInstance().getModule("sys").get("path") ?: error("sys.path indisponível.")
    ensureSysPath(pythonPath, directory.absolutePath)
    ensureSysPath(pythonPath, ytDlpBundle.absolutePath)
    Python.getInstance().getModule("voxstage_youtube").callAttr(
      "configure_runtime", File(context.applicationInfo.nativeLibraryDir, "libvoxstage_qjs.so").absolutePath)
    initialized = true
  }
  private fun call(method: String, vararg args: String): String = try {
    ensureInitialized()
    Python.getInstance().getModule("voxstage_youtube").callAttr(method, *args).toString()
  } catch (error: Exception) {
    JSONObject().put("__voxstage_error", (error.message ?: "Falha no motor do YouTube.").take(1200)).toString()
  }
  @JvmStatic fun archiveJson(action: String, payload: String): String = try {
    if (action == "save") VoxStageArchiveDocuments.save(JSONObject(payload))
    else if (action == "save-status") VoxStageArchiveDocuments.status(JSONObject(payload).optString("token"))
    else {
      ensureInitialized()
      Python.getInstance().getModule("library_archive").callAttr("bridge_json", action, payload).toString()
    }
  } catch (error: Exception) {
    JSONObject().put("error", error.message ?: "Não consegui processar o pacote.").toString()
  }
  @JvmStatic fun searchJson(query: String, includeYoutube: String): String = call("search_json", query, includeYoutube)
  @JvmStatic fun metadataJson(url: String): String = call("metadata_json", url)
  @JvmStatic fun downloadAudio(url: String, directory: String): String = call("download_json", url, directory, "audio")
  @JvmStatic fun downloadVideo(url: String, directory: String): String = call("download_json", url, directory, "video")
  private fun coverCall(method: String, first: String, second: String): String = try {
    ensureInitialized()
    Python.getInstance().getModule("cover_art").callAttr(method, first, second).toString()
  } catch (error: Exception) {
    JSONObject().put("error", (error.message ?: "Falha no provedor de capas.").take(1200)).toString()
  }
  @JvmStatic fun coverSearchJson(query: String, settings: String): String = coverCall("search_json", query, settings)
  @JvmStatic fun coverDownloadJson(url: String, directory: String): String = coverCall("download_json", url, directory)
}
