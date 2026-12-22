// A flat C interface to the parts of Sony's Camera Remote SDK the helper
// uses. The SDK's names stay in this file; the Rust side knows the protocol's
// (see README.md).
//
// Every function is called from one thread. The SDK calls back on its own
// threads, and nothing of the SDK may be called there, so the callbacks only
// pass the news on.

#include <windows.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "CameraRemote_SDK.h"
#include "ICrCameraObjectInfo.h"
#include "IDeviceCallback.h"

namespace cr = SCRSDK;

namespace {

enum Event : int32_t {
    kConnected = 1,
    kDisconnected = 2,
    kFailed = 3,
    kChanged = 4,
    kReconnecting = 5,
    kReconnected = 6,
};

using EventFn = void (*)(void* context, uint64_t camera, int32_t event, uint32_t error);

EventFn g_event = nullptr;
void* g_context = nullptr;

struct Named {
    const char* name;
    uint32_t code;
};

const Named kProperties[] = {
    {"exposure_mode", cr::CrDeviceProperty_ExposureProgramMode},
    {"aperture", cr::CrDeviceProperty_FNumber},
    {"shutter", cr::CrDeviceProperty_ShutterSpeed},
    {"shutter_angle", cr::CrDeviceProperty_ShutterAngle},
    {"iso", cr::CrDeviceProperty_IsoSensitivity},
    {"exposure_index", cr::CrDeviceProperty_ExposureIndex},
    {"gain", cr::CrDeviceProperty_GaindBValue},
    {"exposure_compensation", cr::CrDeviceProperty_ExposureBiasCompensation},
    {"white_balance", cr::CrDeviceProperty_WhiteBalance},
    {"color_temperature", cr::CrDeviceProperty_Colortemp},
    {"focus_mode", cr::CrDeviceProperty_FocusMode},
    {"focus_area", cr::CrDeviceProperty_FocusArea},
    {"picture_profile", cr::CrDeviceProperty_PictureProfile},
    {"creative_look", cr::CrDeviceProperty_CreativeLook},
    {"zoom_position", cr::CrDeviceProperty_ZoomPositionSetting},
    {"recording", cr::CrDeviceProperty_RecordingState},
    {"battery", cr::CrDeviceProperty_BatteryRemain},
    {"battery_level", cr::CrDeviceProperty_BatteryLevel},
    {"media1", cr::CrDeviceProperty_MediaSLOT1_Status},
    {"media1_time", cr::CrDeviceProperty_MediaSLOT1_RemainingTime},
    {"media2", cr::CrDeviceProperty_MediaSLOT2_Status},
    {"media2_time", cr::CrDeviceProperty_MediaSLOT2_RemainingTime},
    {"overheating", cr::CrDeviceProperty_DeviceOverheatingState},
    // Whether the camera takes the actions at the moment.
    {"af", cr::CrDeviceProperty_TrackingOnAndAFOnEnableStatus},
    {"half_press", cr::CrDeviceProperty_S1},
    {"manual_focus", cr::CrDeviceProperty_NearFar},
    {"zoom", cr::CrDeviceProperty_Zoom_Operation_Status},
    {"zoom_speed", cr::CrDeviceProperty_Zoom_Speed_Range},
    {"record_toggle", cr::CrDeviceProperty_MovieRecButtonToggleEnableStatus},
};

struct Token {
    const char* property;
    const char* token;
    int64_t value;
};

const Token kTokens[] = {
    {"exposure_mode", "m", cr::CrExposure_M_Manual},
    {"exposure_mode", "p", cr::CrExposure_P_Auto},
    {"exposure_mode", "a", cr::CrExposure_A_AperturePriority},
    {"exposure_mode", "s", cr::CrExposure_S_ShutterSpeedPriority},
    {"exposure_mode", "auto", cr::CrExposure_Auto},
    {"exposure_mode", "auto_plus", cr::CrExposure_Auto_Plus},
    {"exposure_mode", "movie_p", cr::CrExposure_Movie_P},
    {"exposure_mode", "movie_a", cr::CrExposure_Movie_A},
    {"exposure_mode", "movie_s", cr::CrExposure_Movie_S},
    {"exposure_mode", "movie_m", cr::CrExposure_Movie_M},
    {"exposure_mode", "movie_auto", cr::CrExposure_Movie_Auto},
    {"exposure_mode", "movie_f", cr::CrExposure_Movie_F},
    {"exposure_mode", "sq_p", cr::CrExposure_Movie_SQMotion_P},
    {"exposure_mode", "sq_a", cr::CrExposure_Movie_SQMotion_A},
    {"exposure_mode", "sq_s", cr::CrExposure_Movie_SQMotion_S},
    {"exposure_mode", "sq_m", cr::CrExposure_Movie_SQMotion_M},
    {"exposure_mode", "sq_auto", cr::CrExposure_Movie_SQMotion_AUTO},
    {"exposure_mode", "sq_f", cr::CrExposure_Movie_SQMotion_F},
    {"white_balance", "auto", cr::CrWhiteBalance_AWB},
    {"white_balance", "underwater", cr::CrWhiteBalance_Underwater_Auto},
    {"white_balance", "daylight", cr::CrWhiteBalance_Daylight},
    {"white_balance", "shade", cr::CrWhiteBalance_Shadow},
    {"white_balance", "cloudy", cr::CrWhiteBalance_Cloudy},
    {"white_balance", "tungsten", cr::CrWhiteBalance_Tungsten},
    {"white_balance", "fluorescent", cr::CrWhiteBalance_Fluorescent},
    {"white_balance", "fluorescent_warm", cr::CrWhiteBalance_Fluorescent_WarmWhite},
    {"white_balance", "fluorescent_cool", cr::CrWhiteBalance_Fluorescent_CoolWhite},
    {"white_balance", "fluorescent_day", cr::CrWhiteBalance_Fluorescent_DayWhite},
    {"white_balance", "fluorescent_daylight", cr::CrWhiteBalance_Fluorescent_Daylight},
    {"white_balance", "flash", cr::CrWhiteBalance_Flush},
    {"white_balance", "color_temperature", cr::CrWhiteBalance_ColorTemp},
    {"white_balance", "custom1", cr::CrWhiteBalance_Custom_1},
    {"white_balance", "custom2", cr::CrWhiteBalance_Custom_2},
    {"white_balance", "custom3", cr::CrWhiteBalance_Custom_3},
    {"white_balance", "custom", cr::CrWhiteBalance_Custom},
    {"focus_mode", "mf", cr::CrFocus_MF},
    {"focus_mode", "af_s", cr::CrFocus_AF_S},
    {"focus_mode", "af_c", cr::CrFocus_AF_C},
    {"focus_mode", "af_a", cr::CrFocus_AF_A},
    {"focus_mode", "af_d", cr::CrFocus_AF_D},
    {"focus_mode", "dmf", cr::CrFocus_DMF},
    {"focus_mode", "pf", cr::CrFocus_PF},
    {"focus_area", "wide", cr::CrFocusArea_Wide},
    {"focus_area", "zone", cr::CrFocusArea_Zone},
    {"focus_area", "center", cr::CrFocusArea_Center},
    {"focus_area", "spot_xs", cr::CrFocusArea_Flexible_Spot_XS},
    {"focus_area", "spot_s", cr::CrFocusArea_Flexible_Spot_S},
    {"focus_area", "spot_m", cr::CrFocusArea_Flexible_Spot_M},
    {"focus_area", "spot_l", cr::CrFocusArea_Flexible_Spot_L},
    {"focus_area", "spot_xl", cr::CrFocusArea_Flexible_Spot_XL},
    {"focus_area", "spot", cr::CrFocusArea_Flexible_Spot},
    {"focus_area", "spot_expand", cr::CrFocusArea_Expand_Flexible_Spot},
    {"focus_area", "custom1", cr::CrFocusArea_Flexible_Spot_FreeSize1},
    {"focus_area", "custom2", cr::CrFocusArea_Flexible_Spot_FreeSize2},
    {"focus_area", "custom3", cr::CrFocusArea_Flexible_Spot_FreeSize3},
    {"focus_area", "tracking_wide", cr::CrFocusArea_Tracking_Wide},
    {"focus_area", "tracking_zone", cr::CrFocusArea_Tracking_Zone},
    {"focus_area", "tracking_center", cr::CrFocusArea_Tracking_Center},
    {"focus_area", "tracking_spot_xs", cr::CrFocusArea_Tracking_Flexible_Spot_XS},
    {"focus_area", "tracking_spot_s", cr::CrFocusArea_Tracking_Flexible_Spot_S},
    {"focus_area", "tracking_spot_m", cr::CrFocusArea_Tracking_Flexible_Spot_M},
    {"focus_area", "tracking_spot_l", cr::CrFocusArea_Tracking_Flexible_Spot_L},
    {"focus_area", "tracking_spot_xl", cr::CrFocusArea_Tracking_Flexible_Spot_XL},
    {"focus_area", "tracking_spot", cr::CrFocusArea_Tracking_Flexible_Spot},
    {"focus_area", "tracking_spot_expand", cr::CrFocusArea_Tracking_Expand_Flexible_Spot},
    {"focus_area", "tracking_custom1", cr::CrFocusArea_Tracking_Flexible_Spot_FreeSize1},
    {"focus_area", "tracking_custom2", cr::CrFocusArea_Tracking_Flexible_Spot_FreeSize2},
    {"focus_area", "tracking_custom3", cr::CrFocusArea_Tracking_Flexible_Spot_FreeSize3},
    {"picture_profile", "off", cr::CrPictureProfile_Off},
    {"picture_profile", "pp1", cr::CrPictureProfile_Number1},
    {"picture_profile", "pp2", cr::CrPictureProfile_Number2},
    {"picture_profile", "pp3", cr::CrPictureProfile_Number3},
    {"picture_profile", "pp4", cr::CrPictureProfile_Number4},
    {"picture_profile", "pp5", cr::CrPictureProfile_Number5},
    {"picture_profile", "pp6", cr::CrPictureProfile_Number6},
    {"picture_profile", "pp7", cr::CrPictureProfile_Number7},
    {"picture_profile", "pp8", cr::CrPictureProfile_Number8},
    {"picture_profile", "pp9", cr::CrPictureProfile_Number9},
    {"picture_profile", "pp10", cr::CrPictureProfile_Number10},
    {"picture_profile", "pp11", cr::CrPictureProfile_Number11},
    {"picture_profile", "lut1", cr::CrPictureProfile_LUT_Number1},
    {"picture_profile", "lut2", cr::CrPictureProfile_LUT_Number2},
    {"picture_profile", "lut3", cr::CrPictureProfile_LUT_Number3},
    {"picture_profile", "lut4", cr::CrPictureProfile_LUT_Number4},
    {"creative_look", "st", cr::CrCreativeLook_ST},
    {"creative_look", "pt", cr::CrCreativeLook_PT},
    {"creative_look", "nt", cr::CrCreativeLook_NT},
    {"creative_look", "vv", cr::CrCreativeLook_VV},
    {"creative_look", "vv2", cr::CrCreativeLook_VV2},
    {"creative_look", "fl", cr::CrCreativeLook_FL},
    {"creative_look", "fl2", cr::CrCreativeLook_Film2},
    {"creative_look", "fl3", cr::CrCreativeLook_Film3},
    {"creative_look", "in", cr::CrCreativeLook_IN},
    {"creative_look", "sh", cr::CrCreativeLook_SH},
    {"creative_look", "bw", cr::CrCreativeLook_BW},
    {"creative_look", "se", cr::CrCreativeLook_SE},
    {"creative_look", "custom1", cr::CrCreativeLook_CustomLookOffset + 1},
    {"creative_look", "custom2", cr::CrCreativeLook_CustomLookOffset + 2},
    {"creative_look", "custom3", cr::CrCreativeLook_CustomLookOffset + 3},
    {"creative_look", "custom4", cr::CrCreativeLook_CustomLookOffset + 4},
    {"creative_look", "custom5", cr::CrCreativeLook_CustomLookOffset + 5},
    {"creative_look", "custom6", cr::CrCreativeLook_CustomLookOffset + 6},
    {"recording", "no", cr::CrMovie_Recording_State_Not_Recording},
    {"recording", "yes", cr::CrMovie_Recording_State_Recording},
    {"recording", "failed", cr::CrMovie_Recording_State_Recording_Failed},
    {"recording", "waiting", cr::CrMovie_Recording_State_IntervalRec_Waiting_Record},
    {"battery_level", "empty", cr::CrBatteryLevel_PreEndBattery},
    {"battery_level", "25", cr::CrBatteryLevel_1_4},
    {"battery_level", "50", cr::CrBatteryLevel_2_4},
    {"battery_level", "75", cr::CrBatteryLevel_3_4},
    {"battery_level", "100", cr::CrBatteryLevel_4_4},
    {"battery_level", "33", cr::CrBatteryLevel_1_3},
    {"battery_level", "67", cr::CrBatteryLevel_2_3},
    {"battery_level", "100", cr::CrBatteryLevel_3_3},
    {"battery_level", "power", cr::CrBatteryLevel_USBPowerSupply},
    {"battery_level", "power", cr::CrBatteryLevel_PreEnd_PowerSupply},
    {"battery_level", "power", cr::CrBatteryLevel_1_4_PowerSupply},
    {"battery_level", "power", cr::CrBatteryLevel_2_4_PowerSupply},
    {"battery_level", "power", cr::CrBatteryLevel_3_4_PowerSupply},
    {"battery_level", "power", cr::CrBatteryLevel_4_4_PowerSupply},
    {"battery_level", "none", cr::CrBatteryLevel_Fake},
    {"battery_level", "none", cr::CrBatteryLevel_BatteryNotInstalled},
    {"media1", "ok", cr::CrSlotStatus_OK},
    {"media1", "none", cr::CrSlotStatus_NoCard},
    {"media1", "busy", cr::CrSlotStatus_CardRecognizing},
    {"media1", "error", cr::CrSlotStatus_CardError},
    {"media1", "error", cr::CrSlotStatus_RecognizingOrLockedError},
    {"media1", "error", cr::CrSlotStatus_DBError},
    {"media1", "error", cr::CrSlotStatus_CardLockedAndDBError},
    {"media1", "error", cr::CrSlotStatus_DBError_CantRepairAndNeedFormat},
    {"media1", "error", cr::CrSlotStatus_CardError_ReadOnlyMedia},
    {"overheating", "no", cr::CrDeviceOverheatingState_NotOverheating},
    {"overheating", "soon", cr::CrDeviceOverheatingState_PreOverheating},
    {"overheating", "yes", cr::CrDeviceOverheatingState_Overheating},
    {"af", "on", cr::CrTrackingOnAndAFOnEnableStatus_Enable},
    {"zoom", "on", cr::CrZoomOperationEnableStatus_Enable},
    {"record_toggle", "on", cr::CrMovieRecButtonToggle_Enable},
};

struct Model {
    const char* name;
    cr::CrCameraDeviceModelList model;
    // Its record command switches with every press instead of following
    // "pressed" and "released".
    bool toggles;
};

const Model kModels[] = {
    {"BRC-AM7", cr::CrCameraDeviceModel_BRC_AM7, false},
    {"DSC-RX0M2", cr::CrCameraDeviceModel_DSC_RX0M2, true},
    {"DSC-RX1RM3", cr::CrCameraDeviceModel_DSC_RX1RM3, false},
    {"HXR-NX800", cr::CrCameraDeviceModel_HXR_NX800, false},
    {"ILCE-1", cr::CrCameraDeviceModel_ILCE_1, true},
    {"ILCE-1M2", cr::CrCameraDeviceModel_ILCE_1M2, false},
    {"ILCE-6700", cr::CrCameraDeviceModel_ILCE_6700, false},
    {"ILCE-7C", cr::CrCameraDeviceModel_ILCE_7C, true},
    {"ILCE-7CM2", cr::CrCameraDeviceModel_ILCE_7CM2, false},
    {"ILCE-7CR", cr::CrCameraDeviceModel_ILCE_7CR, false},
    {"ILCE-7M4", cr::CrCameraDeviceModel_ILCE_7M4, false},
    {"ILCE-7M5", cr::CrCameraDeviceModel_ILCE_7M5, false},
    {"ILCE-7RM4", cr::CrCameraDeviceModel_ILCE_7RM4, true},
    {"ILCE-7RM4A", cr::CrCameraDeviceModel_ILCE_7RM4A, true},
    {"ILCE-7RM5", cr::CrCameraDeviceModel_ILCE_7RM5, false},
    {"ILCE-7RM6", cr::CrCameraDeviceModel_ILCE_7RM6, false},
    {"ILCE-7SM3", cr::CrCameraDeviceModel_ILCE_7SM3, true},
    {"ILCE-9M2", cr::CrCameraDeviceModel_ILCE_9M2, true},
    {"ILCE-9M3", cr::CrCameraDeviceModel_ILCE_9M3, false},
    {"ILME-FR7", cr::CrCameraDeviceModel_ILME_FR7, false},
    {"ILME-FX2", cr::CrCameraDeviceModel_ILME_FX2, false},
    {"ILME-FX3", cr::CrCameraDeviceModel_ILME_FX3, false},
    {"ILME-FX3A", cr::CrCameraDeviceModel_ILME_FX3A, false},
    {"ILME-FX30", cr::CrCameraDeviceModel_ILME_FX30, false},
    {"ILME-FX6", cr::CrCameraDeviceModel_ILME_FX6, false},
    {"ILX-LR1", cr::CrCameraDeviceModel_ILX_LR1, false},
    {"MPC-2610", cr::CrCameraDeviceModel_MPC_2610, false},
    {"PXW-Z200", cr::CrCameraDeviceModel_PXW_Z200, false},
    {"PXW-Z300", cr::CrCameraDeviceModel_PXW_Z300, false},
    {"PXW-Z380", cr::CrCameraDeviceModel_PXW_Z380, false},
    {"ZV-E1", cr::CrCameraDeviceModel_ZV_E1, false},
    {"ZV-E10M2", cr::CrCameraDeviceModel_ZV_E10M2, false},
};

const Model* model_named(const std::string& name) {
    for (const auto& model : kModels) {
        if (name == model.name) return &model;
    }
    return nullptr;
}

std::string utf8(const CrChar* text) {
    if (!text || !*text) return {};
    int size = WideCharToMultiByte(CP_UTF8, 0, text, -1, nullptr, 0, nullptr, nullptr);
    if (size <= 1) return {};
    std::string out(static_cast<size_t>(size), '\0');
    WideCharToMultiByte(CP_UTF8, 0, text, -1, out.data(), size, nullptr, nullptr);
    out.resize(static_cast<size_t>(size) - 1);
    return out;
}

template <typename T>
struct Released {
    void operator()(T* object) const {
        if (object) object->Release();
    }
};

// A camera the SDK described, with whatever keeps the description alive.
struct Known {
    std::string key;
    std::string name;
    std::string model;
    std::string address;
    bool usb = false;
    bool ssh = false;
    bool pairing = false;
    std::shared_ptr<void> owner;
    cr::ICrCameraObjectInfo* info = nullptr;
};

std::vector<Known> g_known;

int64_t widen(const uint8_t* bytes, uint32_t type) {
    const bool negative = (type & cr::CrDataType_SignBit) != 0;
    switch (type & 0xF) {
        case cr::CrDataType_UInt8:
            return negative ? static_cast<int64_t>(static_cast<int8_t>(*bytes)) : *bytes;
        case cr::CrDataType_UInt16: {
            uint16_t v;
            std::memcpy(&v, bytes, sizeof v);
            return negative ? static_cast<int64_t>(static_cast<int16_t>(v)) : v;
        }
        case cr::CrDataType_UInt32: {
            uint32_t v;
            std::memcpy(&v, bytes, sizeof v);
            return negative ? static_cast<int64_t>(static_cast<int32_t>(v)) : v;
        }
        case cr::CrDataType_UInt64: {
            int64_t v;
            std::memcpy(&v, bytes, sizeof v);
            return v;
        }
        default:
            return 0;
    }
}

uint32_t width(uint32_t type) {
    switch (type & 0xF) {
        case cr::CrDataType_UInt8: return 1;
        case cr::CrDataType_UInt16: return 2;
        case cr::CrDataType_UInt32: return 4;
        case cr::CrDataType_UInt64: return 8;
        default: return 0;
    }
}

class Watcher final : public cr::IDeviceCallback {
public:
    explicit Watcher(uint64_t camera) : camera_(camera) {}

    void OnConnected(cr::DeviceConnectionVersioin) override {
        opened_ = true;
        tell(kConnected, 0);
    }
    void OnDisconnected(CrInt32u error) override {
        {
            std::lock_guard<std::mutex> lock(mutex_);
            closed_ = true;
        }
        gone_.notify_all();
        tell(kDisconnected, error);
    }
    void OnPropertyChanged() override { tell(kChanged, 0); }
    void OnPropertyChangedCodes(CrInt32u, CrInt32u*) override { tell(kChanged, 0); }
    void OnWarning(CrInt32u warning) override {
        if (warning == cr::CrWarning_Connect_Reconnecting) tell(kReconnecting, 0);
        if (warning == cr::CrWarning_Connect_Reconnected) tell(kReconnected, 0);
    }
    void OnError(CrInt32u error) override { tell(kFailed, error); }

    bool opened() const { return opened_; }
    bool wait_closed(std::chrono::milliseconds time) {
        std::unique_lock<std::mutex> lock(mutex_);
        return gone_.wait_for(lock, time, [this] { return closed_; });
    }

private:
    void tell(Event event, uint32_t error) {
        if (g_event) g_event(g_context, camera_, event, error);
    }

    uint64_t camera_;
    std::atomic<bool> opened_{false};
    std::mutex mutex_;
    std::condition_variable gone_;
    bool closed_ = false;
};

const uint32_t* code_of(const char* name) {
    for (const auto& property : kProperties) {
        if (std::strcmp(property.name, name) == 0) return &property.code;
    }
    return nullptr;
}

}  // namespace

struct CrcCamera {
    Known known;
    Watcher* watcher = nullptr;
    cr::CrDeviceHandle handle = 0;

    bool read_one(uint32_t code, cr::CrDeviceProperty& out) const {
        cr::CrDeviceProperty* list = nullptr;
        CrInt32 count = 0;
        CrInt32u codes[] = {code};
        if (cr::GetSelectDeviceProperties(handle, 1, codes, &list, &count) != cr::CrError_None) {
            return false;
        }
        const bool found = list && count > 0;
        if (found) out = list[0];
        if (list) cr::ReleaseDeviceProperties(handle, list);
        return found;
    }

    uint32_t write(uint32_t code, uint32_t type, int64_t value) const {
        cr::CrDeviceProperty property;
        property.SetCode(code);
        // The value is set as a plain one, whatever list or range it is from.
        property.SetValueType(static_cast<cr::CrDataType>(type & (cr::CrDataType_SignBit | 0xF)));
        property.SetCurrentValue(static_cast<CrInt64u>(value));
        return cr::SetDeviceProperty(handle, &property);
    }

    uint32_t press(uint32_t command) const {
        uint32_t error = cr::SendCommand(handle, command, cr::CrCommandParam_Down);
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
        uint32_t released = cr::SendCommand(handle, command, cr::CrCommandParam_Up);
        return error != cr::CrError_None ? error : released;
    }
};

extern "C" {

struct CrcFound {
    const char* key;
    const char* name;
    const char* model;
    const char* address;
    int32_t usb;
    int32_t ssh;
    int32_t pairing;
};

// Loads the SDK from the program's own directory. 0 for no.
int32_t crc_load() {
    static HMODULE library = nullptr;
    if (library) return 1;
    wchar_t path[MAX_PATH * 4];
    const DWORD size = GetModuleFileNameW(nullptr, path, ARRAYSIZE(path));
    if (size == 0 || size >= ARRAYSIZE(path)) return 0;
    std::wstring file(path, size);
    file.resize(file.find_last_of(L'\\') + 1);
    file += L"Cr_Core.dll";
    library = LoadLibraryExW(file.c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    return library ? 1 : 0;
}

uint32_t crc_version() { return cr::GetSDKVersion(); }

int32_t crc_open(EventFn event, void* context) {
    g_event = event;
    g_context = context;
    return cr::Init(0) ? 1 : 0;
}

void crc_close() {
    g_known.clear();
    cr::Release();
}

int32_t crc_token(uint32_t index, const char** property, const char** token, int64_t* value) {
    if (index >= ARRAYSIZE(kTokens)) return 0;
    *property = kTokens[index].property;
    *token = kTokens[index].token;
    *value = kTokens[index].value;
    return 1;
}

const char* crc_model(uint32_t index) {
    return index < ARRAYSIZE(kModels) ? kModels[index].name : nullptr;
}

uint32_t crc_search(uint8_t seconds, void (*found)(void*, const CrcFound*), void* context) {
    g_known.clear();
    cr::ICrEnumCameraObjectInfo* raw = nullptr;
    const uint32_t error = cr::EnumCameraObjects(&raw, seconds);
    if (!raw) {
        // No camera found is not an error.
        return error == cr::CrError_Adaptor_EnumDevice ? cr::CrError_None : error;
    }
    std::shared_ptr<cr::ICrEnumCameraObjectInfo> all(raw, Released<cr::ICrEnumCameraObjectInfo>());
    for (CrInt32u i = 0; i < all->GetCount(); ++i) {
        auto* info = const_cast<cr::ICrCameraObjectInfo*>(all->GetCameraObjectInfo(i));
        if (!info) continue;
        Known known;
        known.owner = all;
        known.info = info;
        known.model = utf8(info->GetModel());
        known.name = utf8(info->GetName());
        if (known.name.empty()) known.name = known.model;
        known.usb = utf8(info->GetConnectionTypeName()) == "USB";
        known.ssh = info->GetSSHsupport() == cr::CrSSHsupport_ON;
        known.pairing = utf8(info->GetPairingNecessity()) == "ON";
        if (known.usb) {
            // A USB camera's id is its serial number as text.
            known.key = "usb:" + utf8(reinterpret_cast<const CrChar*>(info->GetId()));
        } else {
            known.address = utf8(info->GetIPAddressChar());
            known.key = "net:" + utf8(info->GetMACAddressChar());
        }
        const CrcFound out = {known.key.c_str(),
                              known.name.c_str(),
                              known.model.c_str(),
                              known.address.c_str(),
                              known.usb,
                              known.ssh,
                              known.pairing};
        found(context, &out);
        g_known.push_back(std::move(known));
    }
    return cr::CrError_None;
}

// The camera with `key` from the last search, or one described by its
// address. 0 if neither gives one.
static bool find(const char* key, const char* address, const char* model, int32_t ssh, Known& out,
                 uint32_t& error) {
    error = cr::CrError_None;
    if (key && *key) {
        for (const auto& known : g_known) {
            if (known.key == key) {
                out = known;
                return true;
            }
        }
    }
    const Model* kind = model ? model_named(model) : nullptr;
    unsigned parts[4];
    if (!kind || !address ||
        sscanf_s(address, "%u.%u.%u.%u", &parts[0], &parts[1], &parts[2], &parts[3]) != 4) {
        return false;
    }
    CrInt32u ip = 0;
    // The SDK wants some hardware address that differs between cameras; a
    // locally administered one made of the IP address does.
    CrInt8u mac[6] = {0x02, 0x00, 0, 0, 0, 0};
    for (int i = 0; i < 4; ++i) {
        if (parts[i] > 255) return false;
        ip |= parts[i] << (8 * i);
        mac[2 + i] = static_cast<CrInt8u>(parts[i]);
    }
    cr::ICrCameraObjectInfo* info = nullptr;
    error = cr::CreateCameraObjectInfoEthernetConnection(
        &info, kind->model, ip, mac, ssh ? cr::CrSSHsupport_ON : cr::CrSSHsupport_OFF);
    if (!info) return false;
    out = Known();
    out.owner =
        std::shared_ptr<cr::ICrCameraObjectInfo>(info, Released<cr::ICrCameraObjectInfo>());
    out.info = info;
    out.model = out.name = kind->name;
    out.address = address;
    out.ssh = ssh != 0;
    return true;
}

// 1 for a camera that is known by key or can be reached by its address.
int32_t crc_known(const char* key) {
    for (const auto& known : g_known) {
        if (known.key == key) return 1;
    }
    return 0;
}

uint32_t crc_fingerprint(const char* key, const char* address, const char* model, char* text,
                         uint32_t* size) {
    Known known;
    uint32_t error;
    if (!find(key, address, model, 1, known, error)) {
        return error != cr::CrError_None ? error : cr::CrError_Connect_ConnectIP;
    }
    CrInt32u length = *size;
    error = cr::GetFingerprint(known.info, text, &length);
    *size = length < *size ? length : *size;
    return error;
}

uint32_t crc_connect(uint64_t id, const char* key, const char* address, const char* model,
                     int32_t ssh, const char* user, const char* password, const char* fingerprint,
                     CrcCamera** out) {
    auto camera = std::make_unique<CrcCamera>();
    uint32_t error;
    if (!find(key, address, model, ssh, camera->known, error)) {
        return error != cr::CrError_None ? error : cr::CrError_Connect_Connect;
    }
    camera->watcher = new Watcher(id);
    const bool login = camera->known.ssh;
    error = cr::Connect(camera->known.info, camera->watcher, &camera->handle,
                        cr::CrSdkControlMode_Remote, cr::CrReconnecting_ON, login ? user : nullptr,
                        login ? password : nullptr, login ? fingerprint : nullptr,
                        login ? static_cast<CrInt32u>(std::strlen(fingerprint)) : 0);
    if (error != cr::CrError_None) {
        if (camera->handle) cr::ReleaseDevice(camera->handle);
        // The SDK may still hold the watcher, so it stays.
        return error;
    }
    *out = camera.release();
    return cr::CrError_None;
}

// The live picture comes over HDMI; without it the camera has less to do.
void crc_connected(CrcCamera* camera) {
    cr::SetDeviceSetting(camera->handle, cr::Setting_Key_EnableLiveView,
                         cr::CrDeviceSetting_Disable);
}

void crc_disconnect(CrcCamera* camera) {
    if (!camera) return;
    if (camera->handle) {
        const bool closing = cr::Disconnect(camera->handle) == cr::CrError_None;
        const bool closed = closing && camera->watcher->opened() &&
                            camera->watcher->wait_closed(std::chrono::milliseconds(1500));
        cr::ReleaseDevice(camera->handle);
        if (closed) delete camera->watcher;
    }
    delete camera;
}

// Calls `sink` for each of the helper's properties the camera has. For a
// range, `values` has its smallest and largest value and the step.
uint32_t crc_read(CrcCamera* camera,
                  void (*sink)(void*, const char* name, int64_t value, int32_t writable,
                               int32_t range, const int64_t* values, uint32_t count),
                  void* context) {
    std::vector<CrInt32u> codes;
    for (const auto& property : kProperties) codes.push_back(property.code);
    cr::CrDeviceProperty* list = nullptr;
    CrInt32 count = 0;
    const uint32_t error = cr::GetSelectDeviceProperties(
        camera->handle, static_cast<CrInt32u>(codes.size()), codes.data(), &list, &count);
    if (error != cr::CrError_None) return error;
    for (CrInt32 i = 0; list && i < count; ++i) {
        const cr::CrDeviceProperty& property = list[i];
        if (property.GetPropertyEnableFlag() == cr::CrEnableValue_NotSupported) continue;
        const char* name = nullptr;
        for (const auto& known : kProperties) {
            if (known.code == property.GetCode()) name = known.name;
        }
        const uint32_t type = property.GetValueType();
        const uint32_t size = width(type);
        if (!name || !size) continue;
        const CrInt8u* bytes = property.GetSetValues();
        uint32_t length = property.GetSetValueSize();
        if (!bytes || !length) {
            bytes = property.GetValues();
            length = property.GetValueSize();
        }
        std::vector<int64_t> values;
        for (uint32_t at = 0; bytes && at + size <= length; at += size) {
            values.push_back(widen(bytes + at, type));
        }
        const CrInt64u current = property.GetCurrentValue();
        const int64_t value = widen(reinterpret_cast<const uint8_t*>(&current), type);
        sink(context, name, value, property.IsSetEnableCurrentValue(),
             (type & cr::CrDataType_RangeBit) != 0, values.data(),
             static_cast<uint32_t>(values.size()));
    }
    if (list) cr::ReleaseDeviceProperties(camera->handle, list);
    return cr::CrError_None;
}

uint32_t crc_set(CrcCamera* camera, const char* name, int64_t value) {
    const uint32_t* code = code_of(name);
    if (!code) return cr::CrError_Api;
    // The camera's own dials decide these two until the computer has
    // priority; that ends with the connection.
    if (*code == cr::CrDeviceProperty_ExposureProgramMode ||
        *code == cr::CrDeviceProperty_FocusMode) {
        cr::CrDeviceProperty priority;
        if (camera->read_one(cr::CrDeviceProperty_PriorityKeySettings, priority) &&
            priority.IsSetEnableCurrentValue() &&
            priority.GetCurrentValue() != cr::CrPriorityKey_PCRemote) {
            camera->write(cr::CrDeviceProperty_PriorityKeySettings, priority.GetValueType(),
                          cr::CrPriorityKey_PCRemote);
            std::this_thread::sleep_for(std::chrono::milliseconds(300));
        }
    }
    cr::CrDeviceProperty property;
    if (!camera->read_one(*code, property)) return cr::CrError_Api;
    return camera->write(*code, property.GetValueType(), value);
}

uint32_t crc_af(CrcCamera* camera, int32_t on) {
    cr::CrDeviceProperty status;
    if (camera->read_one(cr::CrDeviceProperty_TrackingOnAndAFOnEnableStatus, status) &&
        status.GetCurrentValue() == cr::CrTrackingOnAndAFOnEnableStatus_Enable) {
        return cr::SendCommand(camera->handle, cr::CrCommandId_TrackingOnAndAFOn,
                               on ? cr::CrCommandParam_Down : cr::CrCommandParam_Up);
    }
    return camera->write(cr::CrDeviceProperty_S1, cr::CrDataType_UInt16,
                         on ? cr::CrLockIndicator_Locked : cr::CrLockIndicator_Unlocked);
}

uint32_t crc_focus(CrcCamera* camera, int32_t steps) {
    return camera->write(cr::CrDeviceProperty_NearFar, cr::CrDataType_Int16, steps);
}

uint32_t crc_zoom(CrcCamera* camera, int32_t speed) {
    return camera->write(cr::CrDeviceProperty_Zoom_Operation, cr::CrDataType_Int8, speed);
}

uint32_t crc_record(CrcCamera* camera, int32_t on) {
    cr::CrDeviceProperty toggle;
    if (camera->read_one(cr::CrDeviceProperty_MovieRecButtonToggleEnableStatus, toggle) &&
        toggle.GetCurrentValue() == cr::CrMovieRecButtonToggle_Enable) {
        return camera->press(cr::CrCommandId_MovieRecButtonToggle);
    }
    const Model* model = model_named(camera->known.model);
    if (model && model->toggles) return camera->press(cr::CrCommandId_MovieRecord);
    return cr::SendCommand(camera->handle, cr::CrCommandId_MovieRecord,
                           on ? cr::CrCommandParam_Down : cr::CrCommandParam_Up);
}

// The protocol's name for an SDK error.
const char* crc_reason(uint32_t error) {
    switch (error) {
        case cr::CrError_Connect_Connect: return "no_usb";
        case cr::CrError_Connect_ConnectIP:
        case cr::CrError_Connect_SSH_ServerConnectFailed:
        case cr::CrError_Connect_SSH_GetFingerprintFailed: return "unreachable";
        case cr::CrError_Connect_Disconnected: return "lost";
        case cr::CrError_Connect_TimeOut:
        case cr::CrError_Reconnect_TimeOut: return "timeout";
        case cr::CrError_Connect_FailRejected: return "rejected";
        case cr::CrError_Connect_FailBusy:
        case cr::CrError_Adaptor_DeviceBusy: return "busy";
        case cr::CrError_Connect_SessionAlreadyOpened: return "in_use";
        case cr::CrError_Connect_SSH_NotSupported: return "no_login";
        case cr::CrError_Connect_SSH_ServerAuthenticationFailed: return "fingerprint";
        case cr::CrError_Connect_SSH_InvalidParameter:
        case cr::CrError_Connect_SSH_UserAuthenticationFailed: return "login";
        case cr::CrError_Connect_HandlePlugin:
        case cr::CrError_Adaptor_HandlePlugin: return "no_adapter";
        default: return "failed";
    }
}

}  // extern "C"
