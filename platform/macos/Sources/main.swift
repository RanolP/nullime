import Cocoa
import InputMethodKit

let connectionName = Bundle.main.infoDictionary?["InputMethodConnectionName"] as? String ?? "dev.ranolp.inputmethod.NullIME_Connection"
// Held for the process lifetime; IMK routes client connections through it.
let server = IMKServer(name: connectionName, bundleIdentifier: Bundle.main.bundleIdentifier)
NSLog("NullIME: server %@ ready (%@)", connectionName, server == nil ? "FAILED" : "ok")

NSApplication.shared.run()
