import UIKit

@main
class AppDelegate: UIResponder, UIApplicationDelegate {
  // React Native 0.85 still reads the app delegate's window, for example when
  // a LogBox closes. The scene delegate sets it.
  var window: UIWindow?

  func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
  ) -> Bool {
    true
  }
}
