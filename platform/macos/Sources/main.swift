import Cocoa
import InputMethodKit

// One process serves every app: read the dictionary once, before any client connects.
let dictionaryPath = (Bundle.main.resourceURL ?? Bundle.main.bundleURL).appendingPathComponent("nullime-ja.dict").path
NSLog("NullIME: %@", loadDictionary(path: dictionaryPath))

let connectionName = Bundle.main.infoDictionary?["InputMethodConnectionName"] as? String ?? "dev.ranolp.inputmethod.NullIME_Connection"
// Held for the process lifetime; IMK routes client connections through it.
let server = IMKServer(name: connectionName, bundleIdentifier: Bundle.main.bundleIdentifier)
NSLog("NullIME: server %@ ready (%@)", connectionName, server == nil ? "FAILED" : "ok")

NSApplication.shared.run()
