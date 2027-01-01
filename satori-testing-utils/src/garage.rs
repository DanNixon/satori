use s3::{Bucket, BucketConfiguration, Region, creds::Credentials};

pub const ACCESS_KEY: &str = "garageadmin";
pub const SECRET_KEY: &str = "garageadminsecret";
pub const REGION: &str = "garage";

pub fn endpoint() -> String {
    std::env::var("SATORI_GARAGE_ENDPOINT").unwrap_or_else(|_| "http://localhost:3900".to_string())
}

pub fn set_credential_env_vars() {
    unsafe {
        std::env::set_var("AWS_ACCESS_KEY_ID", ACCESS_KEY);
        std::env::set_var("AWS_SECRET_ACCESS_KEY", SECRET_KEY);
        std::env::set_var("AWS_REGION", REGION);
        std::env::set_var("AWS_DEFAULT_REGION", REGION);
    }
}

pub async fn create_bucket(name: &str) -> Box<Bucket> {
    Bucket::create_with_path_style(
        name,
        Region::Custom {
            region: REGION.to_string(),
            endpoint: endpoint(),
        },
        Credentials::new(Some(ACCESS_KEY), Some(SECRET_KEY), None, None, None).unwrap(),
        BucketConfiguration::default(),
    )
    .await
    .unwrap()
    .bucket
}

pub fn bucket(name: &str) -> Box<Bucket> {
    Bucket::new(
        name,
        Region::Custom {
            region: REGION.to_string(),
            endpoint: endpoint(),
        },
        Credentials::new(Some(ACCESS_KEY), Some(SECRET_KEY), None, None, None).unwrap(),
    )
    .unwrap()
    .with_path_style()
}

pub async fn clear_bucket(bucket: &Bucket) {
    for page in bucket.list(String::new(), None).await.unwrap() {
        for object in page.contents {
            bucket.delete_object(object.key).await.unwrap();
        }
    }
}
